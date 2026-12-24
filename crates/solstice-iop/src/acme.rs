//! The 2617 LAN IOP's Acme LAN stack: the LLC program `a1000040` above the Ethernet MAC/LAP
//! program `a1000049`, as the CISC machine's 2617 port presents it.
//!
//! Acme is the CISC generation's LAN interface, not Bali's: its LAP/LLC records are the
//! `0x0390`-`0x0394` family at record `+0x06`, asynchronous, one SAP per request, with m68k
//! pointers into the IOP's address space.  It shares the Ethernet frame transport with the RISC
//! port (`solstice_devices::ethernet`) and nothing of `crate::lan`'s record codecs.
//!
//! * [`guest`] -- the m68k guest storage as the codec reads it: 32-bit big-endian pointers,
//!   translated and bounds-checked, never cast to host structs.
//! * [`codec`] -- the records: decoded requests, the encoded completions, the SAP-class mapping
//!   and the LCS error mapping.
//! * [`link`] -- the link the port keeps: Detached, Ready or Stopping, the station address,
//!   and a trace line for each change.
//! * [`port`] -- the system's boundary, the whole IOP stack replaced: the LLC's activation, the
//!   configurations its layers fetch, the LLC connection and the port's status.
//! * [`risc`] -- the same card on the RISC machine's bus: an IOP of its own beside the load
//!   source's, its control connection and the port behind the RISC bus's controller interface.
//! * [`ip`] -- the IOP's IP assist (`0x0700`, `0x0710`, `0x0720`, `0x4720`): its records are the
//!   RISC LAN IOP's, so it takes `crate::lan`'s framing and record constants.
//! * [`ipx`] -- IPX, which the system runs itself: its frames are unit data on the SAP its
//!   circuit registers, counted by framing; Novell's raw 802.3 is dropped.
//! * [`v2`] -- the 2625, the same port as OS/400 V2 drives it: one program for both layers,
//!   its own SAP, registration and MAC-configuration records.

use solstice_bus::declared::Declared;

pub mod codec;
pub mod guest;
pub mod ip;
pub mod ipx;
pub mod link;
pub mod port;
pub mod risc;
pub mod v2;
#[cfg(test)]
mod tests;

pub use codec::{sap_class, Op};
pub use link::{AcmeLink, LinkState};

/// The LAP initialization's media byte (result `+0x1d`) a 2617 port reports.  `0`, `1` and
/// `0x20` lead interface activation to SAP setup by different branches and `3` selects the
/// frame-relay path; which non-3 value names Ethernet is not proved.
pub const MEDIA_BYTE: Declared<u8> = Declared::new(
    0,
    "declared — the 2617's LAP-init media byte; 0 is the likeliest Ethernet value, not a proved one (only 3 = frame relay is demonstrated)",
);

/// The logical programs of a 2617 port: the LLC the higher task connects to, the Ethernet
/// MAC/LAP below it.
pub const LLC_PROGRAM: u32 = 0xa100_0040;
pub const ETHERNET_MAC_PROGRAM: u32 = 0xa100_0049;

/// The LAN IOP a port stands in for: the card type the system's resource scan table names, and
/// with it the generation of records the system sends the port.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LanCard {
    /// The 2617 Ethernet IOP, as V3R1 and later drive it (and the RISC systems that keep it).
    #[default]
    C2617,
    /// The 2625 Ethernet IOP, OS/400 V2's: the same port, its records [`v2`]'s.
    C2625,
}

impl LanCard {
    pub const ALL: [LanCard; 2] = [LanCard::C2617, LanCard::C2625];

    /// The card's type and model, its resource scan table entries'.
    pub const fn part(self) -> (&'static str, &'static str) {
        match self {
            LanCard::C2617 => ("2617", "001"),
            LanCard::C2625 => ("2625", "001"),
        }
    }

    /// The card a type and model name, if it is one of these.
    pub fn of(ccin: &str, model: &str) -> Option<LanCard> {
        LanCard::ALL.into_iter().find(|c| c.part() == (ccin, model))
    }

    /// The card's name, its type: "2617" or "2625".
    pub const fn name(self) -> &'static str {
        self.part().0
    }
}

// a CISC snapshot carries the card its port ran as (the MFIOP's state): a resume under the other
// card is refused
solstice_formats::state_enum!(LanCard { C2617, C2625 });

/// Every value this module asserts rather than derives, with its source.
pub fn declarations() -> Vec<(&'static str, String, &'static str)> {
    vec![
        ("ACME_MEDIA_BYTE", format!("{:#04x}", MEDIA_BYTE.value()), MEDIA_BYTE.source),
    ]
}
