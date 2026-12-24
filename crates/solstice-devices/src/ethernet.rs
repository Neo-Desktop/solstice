//! An Ethernet segment the LAN port sends to and receives from: whole frames,
//! destination MAC first, no preamble and no frame check sequence.
//!
//! The port (`solstice_iop::lan`) builds and strips every header the system does
//! not; this is only the wire.  The host carries it (`solstice_host::net`: a TAP
//! interface, vmnet); [`FakePort`] carries it for tests.
//!
//! Reference: IEEE Std 802.3 for the frame (docs/references.md).

use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;

pub use solstice_host::net::{padded, EthernetPort, Mac, Waker, MAX_FRAME, MIN_FRAME, TAP_QUEUE_MAX};

/// Two queues, for tests: what the port sent, and what the test delivers.
#[derive(Clone, Default)]
pub struct FakePort {
    pub sent: Rc<RefCell<Vec<Vec<u8>>>>,
    pub inbound: Rc<RefCell<VecDeque<Vec<u8>>>>,
    /// Why the link is down, while the test holds it down ([`FakePort::link`]).
    pub link: Rc<RefCell<Option<String>>>,
}

impl FakePort {
    pub fn new() -> FakePort {
        FakePort::default()
    }
    /// Deliver `frame` to the port, as the wire would.
    pub fn deliver(&self, frame: Vec<u8>) {
        self.inbound.borrow_mut().push_back(frame);
    }
    /// Take the link down (`Some(why)`: the cable pulled) or bring it back (`None`).  While it
    /// is down a send is refused, as a downed TAP interface refuses a write.
    pub fn link(&self, down: Option<&str>) {
        *self.link.borrow_mut() = down.map(str::to_string);
    }
}

impl EthernetPort for FakePort {
    fn send(&mut self, frame: &[u8]) -> Result<(), String> {
        let f = padded(frame)?;
        if let Some(why) = self.link.borrow().as_ref() {
            return Err(format!("the link is down: {why}"));
        }
        self.sent.borrow_mut().push(f.into_owned());
        Ok(())
    }
    fn recv(&mut self) -> Option<Vec<u8>> {
        self.inbound.borrow_mut().pop_front()
    }
    fn describe(&self) -> String {
        "a test wire".into()
    }
    fn link_down(&self) -> Option<String> {
        self.link.borrow().clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_short_frame_is_padded_and_a_long_one_refused() {
        let mut p = FakePort::new();
        p.send(&[0xff; 42]).unwrap();
        assert_eq!(p.sent.borrow()[0].len(), MIN_FRAME);
        assert!(p.send(&[0; MAX_FRAME + 1]).is_err());
        assert!(p.send(&[0; 10]).is_err());
    }

    #[test]
    fn a_fake_ports_link_refuses_sends_while_down() {
        let mut p = FakePort::new();
        p.link(Some("cable pulled"));
        assert_eq!(p.link_down().as_deref(), Some("cable pulled"));
        assert!(p.send(&[0; 60]).is_err());
        p.link(None);
        p.send(&[0; 60]).unwrap();
        assert_eq!(p.sent.borrow().len(), 1);
    }
}
