//! A LAN side: the switch on an Ethernet, as a data link switch stands on its LAN.
//!
//! The stations named in its `[[lan]]` table are on the Ethernet (`stations`); the far stations
//! (`remotes`) are reached through other switches.  For each pair of one and the other there is a
//! [`DlswPort`]: on the Ethernet it is the far station -- frames from the station to that address
//! are its, and its frames go out from that address -- and it ends the station's logical link
//! there, carrying it as a circuit.  A port answers a CANUREACH for its station only once the
//! station has shown it is there (a frame of its, or its answer to a TEST).

use super::port::DlswPort;
use solstice_host::net::EthernetPort;
use solstice_lan_iop::llc2::from_ethernet;
use std::time::Duration;

/// Runs the LAN side on `wire` (the TAP named `name` in the log) until its wire ends or the
/// Meridian stops.
pub fn run(name: String, mut wire: Box<dyn EthernetPort>, mut ports: Vec<DlswPort>) {
    for p in &ports {
        let (local, remote) = p.stations();
        crate::ctx::say(&format!(
            "          [{name}] on {}: station {} reaches {} through DLSw",
            wire.describe(),
            crate::wire::written(&local),
            crate::wire::written(&remote)
        ));
    }
    while !crate::ctx::stopped() {
        while let Some(frame) = wire.recv() {
            let Some((to, from, _)) = from_ethernet(&frame) else {
                continue;
            };
            if let Some(p) = ports.iter_mut().find(|p| p.stations() == (from, to)) {
                let _ = p.send(&frame);
            }
        }
        for p in ports.iter_mut() {
            while let Some(frame) = p.recv() {
                if let Err(e) = wire.send(&frame) {
                    crate::ctx::say(&format!("          [{name}] not sent to the LAN: {e}"));
                }
            }
        }
        if let Some(why) = wire.ended() {
            crate::ctx::say(&format!("          [{name}] the wire has ended: {why}"));
            return;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
}
