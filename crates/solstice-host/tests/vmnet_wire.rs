//! The macOS wire opened for real: an interface started through Apple's vmnet, a frame put on
//! it and the answer taken off it, and the interface stopped.
//!
//! vmnet is reserved to a run that is root or carries Apple's restricted
//! `com.apple.vm.networking` entitlement, so this is `#[ignore]`d as the Windows TAP test is,
//! and run by hand on a Mac.  Build first, then run the binary as root, so nothing in `target`
//! is left owned by root:
//!
//! ```text
//! cargo test -p solstice-host --test vmnet_wire --no-run
//! sudo ./target/debug/deps/vmnet_wire-<hash> --ignored --nocapture
//! ```
//!
//! Unprivileged it skips, saying so, rather than failing.
#![cfg(target_os = "macos")]

use solstice_host::net::vmnet::{open, Mode, Request};
use solstice_host::net::Address;
use std::time::{Duration, Instant};

/// An address as the declaration spells it.
fn address(text: &str) -> Address<'_> {
    let (ip, prefix) = text.split_once('/').map_or((text, None), |(ip, p)| (ip, p.parse().ok()));
    Address { text, read: ip.parse().ok().map(|ip| (ip, prefix)) }
}

const GUEST_MAC: [u8; 6] = [0x02, 0x00, 0x5e, 0x00, 0x00, 0x01];

/// An ARP request asking who holds `target`, from `GUEST_MAC` at `sender`.
fn arp_request(sender: [u8; 4], target: [u8; 4]) -> Vec<u8> {
    let mut f = Vec::with_capacity(42);
    f.extend_from_slice(&[0xff; 6]); // to the broadcast address
    f.extend_from_slice(&GUEST_MAC);
    f.extend_from_slice(&[0x08, 0x06]); // ARP
    f.extend_from_slice(&[0x00, 0x01, 0x08, 0x00, 0x06, 0x04, 0x00, 0x01]); // Ethernet/IPv4, request
    f.extend_from_slice(&GUEST_MAC);
    f.extend_from_slice(&sender);
    f.extend_from_slice(&[0x00; 6]); // the MAC being asked for
    f.extend_from_slice(&target);
    f
}

/// Whether `frame` is the ARP reply that `target` is held, addressed to this port.
fn is_arp_reply_from(frame: &[u8], target: [u8; 4]) -> bool {
    frame.len() >= 42
        && frame[0..6] == GUEST_MAC
        && frame[12..14] == [0x08, 0x06]
        && frame[20..22] == [0x00, 0x02] // a reply
        && frame[28..32] == target
}

#[test]
#[ignore = "vmnet needs root (or Apple's com.apple.vm.networking entitlement): see the file's head"]
fn a_shared_vmnet_interface_opens_answers_the_guests_arp_and_closes() {
    let dir = std::env::temp_dir().join(format!("solstice-vmnet-wire-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("the machine directory");
    // the network the default declaration asks for on a Mac (`config::macos_shared_lan`)
    let request = Request {
        mode: Mode::Shared,
        host_address: Some(address("192.168.251.1/24")),
        guest_address: Some(address("192.168.251.113")),
        dhcp_end: Some(address("192.168.251.100")),
        machine: &dir,
        ..Request::default()
    };
    let (mut port, settings) = match open(&request) {
        Ok(wire) => wire,
        Err(e) if e.permission => {
            eprintln!();
            eprintln!("SKIPPED: this test needs root.  vmnet is reserved to a run that is root or");
            eprintln!("         carries Apple's restricted com.apple.vm.networking entitlement");
            eprintln!("         (Apple approval required).  vmnet said: {}", e.message);
            eprintln!();
            eprintln!("         To run it, build as yourself and run the binary as root, so that");
            eprintln!("         nothing under target/ is left owned by root:");
            eprintln!();
            eprintln!("           cargo test -p solstice-host --test vmnet_wire --no-run");
            eprintln!("           sudo {} --ignored --nocapture", std::env::args().next().unwrap_or_else(|| "<the test binary>".to_string()));
            eprintln!();
            let _ = std::fs::remove_dir_all(&dir);
            return;
        }
        Err(e) => panic!("vmnet did not start: {}", e.message),
    };
    println!("settings: {settings}");
    println!("describe: {}", port.describe());
    assert!(settings.starts_with("vmnet shared NAT; gateway 192.168.251.1"), "{settings}");
    assert!(settings.contains("set OS/400 IP 192.168.251.113"), "{settings}");
    assert_eq!(port.describe(), "vmnet shared");
    assert_eq!(port.ended(), None, "the wire carries frames");

    // the wire both ways: the host holds the gateway address and answers for it
    let gateway = [192, 168, 251, 1];
    port.send(&arp_request([192, 168, 251, 113], gateway)).expect("the frame goes on the wire");
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut answered = None;
    let mut seen = 0usize;
    while Instant::now() < deadline && answered.is_none() {
        match port.recv() {
            Some(frame) => {
                seen += 1;
                if is_arp_reply_from(&frame, gateway) {
                    answered = Some(frame);
                }
            }
            None => std::thread::sleep(Duration::from_millis(10)),
        }
    }
    let reply = answered.unwrap_or_else(|| panic!("no ARP reply for the gateway in 5 s ({seen} frames arrived)"));
    println!("the gateway answers: {:02x?} ({seen} frames seen)", &reply[6..12]);
    assert_eq!(port.ended(), None, "the wire still carries frames");
    drop(port); // the interface is stopped
    let _ = std::fs::remove_dir_all(&dir);
}
