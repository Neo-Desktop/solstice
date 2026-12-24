//! The 2617 port's link: what the system-side port ([`super::port::AcmePort`]) keeps of the
//! IOP's Acme controller now that the IOP's stack is replaced -- whether the LLC connection is
//! up, the station address, and a trace line for each change.
//!
//! ```text
//!              LLC connection opened (LAP initialized)
//!  Detached --------------------------------------------> Ready
//!     ^                                                     |
//!     +---------------- Stopping <--------------------------+
//!          deactivate                link loss
//! ```
//!
//! The IOP's own raw timers, its SAP state machine and its record boundary are not modelled:
//! the port answers each request when it is asked, so no deadline is ever armed.

/// The link's state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkState {
    Detached,
    Ready,
    /// The carrier was lost while the link was up: the LLC stops until the line is deactivated.
    Stopping,
}

impl LinkState {
    pub const fn name(&self) -> &'static str {
        match self {
            LinkState::Detached => "Detached",
            LinkState::Ready => "Ready",
            LinkState::Stopping => "Stopping",
        }
    }
}

/// The 2617 port's link.
#[derive(Clone, Debug)]
pub struct AcmeLink {
    pub state: LinkState,
    /// The LAP initialization's media byte: declared ([`super::MEDIA_BYTE`]), traced, never named.
    pub media: u8,
    pub mac: [u8; 6],
    /// The trace lines since the last [`AcmeLink::take_trace`].
    pub trace: Vec<String>,
}

impl AcmeLink {
    pub fn new(mac: [u8; 6], media: u8) -> AcmeLink {
        AcmeLink { state: LinkState::Detached, media, mac, trace: Vec::new() }
    }

    fn go(&mut self, step: u64, to: LinkState, what: impl std::fmt::Display) {
        self.trace.push(format!("ACME| step {step} {} -> {}: {what}", self.state.name(), to.name()));
        self.state = to;
    }

    /// The trace lines since the last call.
    pub fn take_trace(&mut self) -> Vec<String> {
        std::mem::take(&mut self.trace)
    }

    /// The LLC connection opened: the LAP initializes (status 0) and the link is `Ready`.
    /// A link not `Detached` is deactivated first.
    pub fn connected(&mut self, step: u64, correlation: u32) {
        if self.state != LinkState::Detached {
            self.deactivate(step);
        }
        let station = self.mac.iter().map(|b| format!("{b:02x}")).collect::<Vec<_>>().join(":");
        let what = format!("LAP initialized: media byte {:#04x} (declared), station {station} correlation {correlation:#010x} status 0x00000000", self.media);
        self.go(step, LinkState::Ready, what);
    }

    /// The carrier is lost: a `Ready` link stops; any other says nothing again.
    pub fn link_lost(&mut self, step: u64) {
        if self.state != LinkState::Ready {
            let s = self.state;
            self.go(step, s, "link loss again: suppressed");
            return;
        }
        self.go(step, LinkState::Stopping, "link lost: LLC stop");
    }

    /// Deactivate (the line varied off, the LLC connection closed): `Detached`.  A second
    /// deactivation does nothing.
    pub fn deactivate(&mut self, step: u64) {
        if self.state == LinkState::Detached {
            self.go(step, LinkState::Detached, "deactivate: already detached, nothing to do");
            return;
        }
        self.go(step, LinkState::Detached, "deactivated op 0x0384");
    }
}

solstice_formats::state_struct!(AcmeLink { state, media, mac } skip { trace = Vec::new() });

impl solstice_formats::state::State for LinkState {
    fn put(&self, w: &mut solstice_formats::state::Writer) {
        w.u8(match self {
            LinkState::Detached => 0,
            LinkState::Ready => 1,
            LinkState::Stopping => 2,
        });
    }
    fn get(r: &mut solstice_formats::state::Reader) -> Result<Self, solstice_formats::state::StateError> {
        Ok(match r.u8()? {
            0 => LinkState::Detached,
            1 => LinkState::Ready,
            2 => LinkState::Stopping,
            _ => return Err(r.error("not an Acme link state")),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MAC: [u8; 6] = [0x02, 0x04, 0xac, 0x03, 0x32, 0x32];

    #[test]
    fn a_connection_readies_the_link_a_loss_stops_it_once_and_deactivation_detaches_it() {
        let mut l = AcmeLink::new(MAC, 0);
        l.connected(10, 0x1111_2222);
        assert_eq!(l.state, LinkState::Ready);
        l.link_lost(20);
        assert_eq!(l.state, LinkState::Stopping);
        l.link_lost(30);
        assert_eq!(l.state, LinkState::Stopping);
        l.deactivate(40);
        assert_eq!(l.state, LinkState::Detached);
        l.deactivate(50);
        let t = l.take_trace();
        assert_eq!(t.len(), 5, "{t:?}");
        assert!(t[0].contains("Detached -> Ready") && t[0].contains("02:04:ac:03:32:32"), "{}", t[0]);
        assert!(t[2].contains("suppressed") && t[4].contains("already detached"), "{t:?}");
        assert!(l.take_trace().is_empty());
    }

    #[test]
    fn a_connection_to_a_link_left_stopping_deactivates_it_first() {
        let mut l = AcmeLink::new(MAC, 0);
        l.connected(10, 1);
        l.link_lost(20);
        l.connected(30, 2);
        assert_eq!(l.state, LinkState::Ready);
        let t = l.take_trace();
        assert!(t[2].contains("Stopping -> Detached") && t[3].contains("Detached -> Ready"), "{t:?}");
    }
}
