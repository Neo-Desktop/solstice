//! Apple's vmnet: the wire as a shared NAT, a host-only network or a bridge to a physical
//! interface.  macOS carries it; on any other host [`open`] refuses, saying so.

use super::{Address, EthernetPort};
use crate::os::imp;
use std::path::Path;

/// The network vmnet gives the wire.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// A NAT the host shares, with DHCP.
    Shared,
    /// A network of the host's alone, no DHCP.
    HostOnly,
    /// A bridge to a physical interface.
    Bridged,
}

impl std::fmt::Display for Mode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.pad(match self {
            Mode::Shared => "shared",
            Mode::HostOnly => "host-only",
            Mode::Bridged => "bridged",
        })
    }
}

/// What the declaration asks of vmnet.
#[derive(Clone, Copy, Debug)]
pub struct Request<'a> {
    pub mode: Mode,
    /// The physical interface a bridge is to.
    pub interface: Option<&'a str>,
    /// The host-only network's UUID.
    pub network_id: Option<&'a str>,
    pub host_address: Option<Address<'a>>,
    pub guest_address: Option<Address<'a>>,
    pub dhcp_end: Option<Address<'a>>,
    pub gateway: Option<Address<'a>>,
    pub dns: Option<Address<'a>>,
    /// The machine directory, which names the holder of a shared-NAT address's reservation.
    pub machine: &'a Path,
}

impl Default for Request<'_> {
    fn default() -> Self {
        Request {
            mode: Mode::Shared,
            interface: None,
            network_id: None,
            host_address: None,
            guest_address: None,
            dhcp_end: None,
            gateway: None,
            dns: None,
            machine: Path::new(""),
        }
    }
}

/// Why vmnet cannot be the wire: in words, and whether it is a want of permission (the run
/// is neither root nor entitled) or another machine holding the shared-NAT guest address.
#[derive(Debug)]
pub struct OpenError {
    pub message: String,
    pub permission: bool,
    pub collision: bool,
}

/// The wire vmnet gives as `request` asks, and the settings the guest is to be given, in
/// words.
pub fn open(request: &Request<'_>) -> Result<(Box<dyn EthernetPort>, String), OpenError> {
    imp::net::vmnet::open(request)
}
