//! The LAN port's declaration: the `[lan]` table of a chassis file, and the adapter's address.
//! The wire itself -- a host TAP interface, vmnet -- is the host's (`solstice_host::net`),
//! which explains every refusal: what failed, why, and what to do.

use std::net::{Ipv4Addr, Ipv6Addr};

use crate::topology::py_repr;

/// The adapter's burned-in address when the chassis names none and the service processor holds
/// no system unique ID: locally administered.
pub const DEFAULT_MAC: &str = "02:00:35:27:23:01";

/// A `[lan]` declaration the machine cannot carry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EthernetError(pub String);

impl std::fmt::Display for EthernetError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for EthernetError {}

fn refuse<T>(message: String) -> Result<T, EthernetError> {
    Err(EthernetError(message))
}

pub use solstice_host::net::tap::{exists, is_up, Tap, TapError};

/// An adapter's address: six bytes, printed as six lower-case hex bytes separated by colons.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Mac(pub [u8; 6]);

impl std::fmt::Display for Mac {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&format_mac(&self.0))
    }
}

/// A `[lan]` key's value as the file spells it, and what it reads as.  The file is written back,
/// and a refusal names the value, exactly as it was written; the value is read from it once,
/// when the file is read, and a value that does not read is refused where the declaration's
/// check reaches its key (a key the wire does not use is not read at all).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Spelled<T, E> {
    text: String,
    read: Result<T, E>,
}

impl<T, E> Spelled<T, E> {
    /// The value as the file spells it.
    pub fn text(&self) -> &str {
        &self.text
    }

    /// What the spelling reads as.
    pub fn read(&self) -> Result<&T, &E> {
        self.read.as_ref()
    }
}

impl<T, E> std::fmt::Display for Spelled<T, E> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.text)
    }
}

/// A key's spelling, "" when the file gives none.
pub fn spelled<T, E>(value: &Option<Spelled<T, E>>) -> &str {
    value.as_ref().map_or("", Spelled::text)
}

/// `[lan] mac`: the adapter's address as the file spells it (any case).
pub type LanMac = Spelled<Mac, EthernetError>;

impl LanMac {
    pub fn new(text: &str) -> LanMac {
        Spelled { text: text.to_string(), read: parse_mac(text) }
    }
}

/// An IPv4 address with the prefix length a '/' after it gives (`None`: no '/').
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ipv4Interface {
    pub ip: Ipv4Addr,
    pub prefix: Option<u32>,
}

impl Ipv4Interface {
    /// The prefix length: a lone address is a /32.
    pub fn prefix_len(&self) -> u32 {
        self.prefix.unwrap_or(32)
    }
}

/// Why a spelling is no IPv4 address.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AddressFault {
    /// An IPv6 address.
    Ipv6,
    /// Neither.
    NotAnAddress,
}

/// A `[lan]` address as the file spells it: an IPv4 address, with a prefix after a '/' (a
/// length or a dotted mask) when the file writes one.
pub type LanAddress = Spelled<Ipv4Interface, AddressFault>;

impl LanAddress {
    pub fn new(text: &str) -> LanAddress {
        Spelled { text: text.to_string(), read: ipv4_interface(text) }
    }

    /// The address alone, when the spelling is one: an IPv4 address with no prefix.
    pub fn address(&self) -> Option<Ipv4Addr> {
        self.read.ok().filter(|i| i.prefix.is_none()).map(|i| i.ip)
    }
}

/// The six bytes of a MAC address "aa:bb:cc:dd:ee:ff"; a group address is refused (an
/// adapter's own address is an individual one).
pub fn parse_mac(text: &str) -> Result<Mac, EthernetError> {
    let parts: Vec<&str> = text.split(':').collect();
    let bytes: Option<Vec<u8>> = (parts.len() == 6)
        .then(|| {
            parts
                .iter()
                .map(|p| (p.len() == 2 && p.bytes().all(|b| b.is_ascii_hexdigit())).then(|| u8::from_str_radix(p, 16).ok()).flatten())
                .collect()
        })
        .flatten();
    let Some(bytes) = bytes else {
        return refuse(format!(
            "[lan] mac = {}: six hex bytes separated by colons, e.g. \"02:00:35:27:23:01\"",
            py_repr(text)
        ));
    };
    let mac = [bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5]];
    if mac[0] & 1 != 0 {
        return refuse(format!(
            "[lan] mac = {text}: a group (multicast) address; an adapter's own address has bit 0 of the first byte clear"
        ));
    }
    if mac == [0; 6] {
        return refuse(format!("[lan] mac = {text}: all zero is no address"));
    }
    Ok(Mac(mac))
}

pub fn format_mac(mac: &[u8; 6]) -> String {
    mac.iter().map(|b| format!("{b:02x}")).collect::<Vec<_>>().join(":")
}

/// The adapter's address a system unique ID gives: its six bytes, with the first byte's
/// locally-administered bit (0x02) set and its group bit (0x01) clear (IEEE 802, the
/// universal/local and individual/group bits), so the address is never a vendor's and never a
/// group's.  `None` for no ID: absent, or all zero (a factory-blank record).
pub fn mac_from_unique_id(unique_id: Option<[u8; 6]>) -> Option<[u8; 6]> {
    let uid = unique_id.filter(|u| u.iter().any(|b| *b != 0))?;
    let mut mac = uid;
    mac[0] = (uid[0] | 0x02) & !0x01;
    Some(mac)
}

/// An interface name the host takes as it is ([`solstice_host::net::tap::check_name`]).
pub fn check_name(name: &str) -> Result<(), EthernetError> {
    solstice_host::net::tap::check_name(name).map_err(|why| EthernetError(format!("[lan] tap = {}: {why}", py_repr(name))))
}

/// The `[lan]` table's fields that its check reads.
pub struct EthernetDeclaration<'a> {
    pub tap: Option<&'a str>,
    pub create: bool,
    pub host_address: Option<&'a LanAddress>,
    pub mac: Option<&'a LanMac>,
}

/// An IPv4 address with its prefix length, as `ipaddress.ip_interface` reads "a.b.c.d/n" (the
/// prefix a length or a dotted mask).
pub fn ipv4_interface(text: &str) -> Result<Ipv4Interface, AddressFault> {
    let (addr, prefix) = match text.split_once('/') {
        Some((a, p)) => (a, Some(p)),
        None => (text, None),
    };
    let ip: Ipv4Addr = match addr.parse() {
        Ok(ip) => ip,
        Err(_) if addr.parse::<Ipv6Addr>().is_ok() => return Err(AddressFault::Ipv6),
        Err(_) => return Err(AddressFault::NotAnAddress),
    };
    let given = |n: u32| Ok(Ipv4Interface { ip, prefix: Some(n) });
    let Some(prefix) = prefix else { return Ok(Ipv4Interface { ip, prefix: None }) };
    if let Ok(n) = prefix.parse::<u32>() {
        return if n <= 32 && !prefix.starts_with('+') { given(n) } else { Err(AddressFault::NotAnAddress) };
    }
    let mask: Ipv4Addr = prefix.parse().map_err(|_| AddressFault::NotAnAddress)?;
    let bits = u32::from(mask);
    let ones = bits.leading_ones();
    if bits == u32::MAX.checked_shl(32 - ones).unwrap_or(0) || (ones == 32 && bits == u32::MAX) {
        return given(ones);
    }
    let zeros = bits.leading_zeros(); // a host mask
    if bits == u32::MAX.checked_shr(zeros).unwrap_or(0) {
        return given(zeros);
    }
    Err(AddressFault::NotAnAddress)
}

/// Refuse a `[lan]` declaration the machine cannot carry.
pub fn check_section(sec: &EthernetDeclaration<'_>) -> Result<(), EthernetError> {
    if let Some(mac) = sec.mac {
        mac.read().map_err(|e| EthernetError(format!("[lan] mac = {mac}: {}", e.0)))?;
    }
    if let Some(tap) = sec.tap {
        check_name(tap)?;
    }
    if let Some(ha) = sec.host_address {
        if !sec.create {
            return refuse(format!(
                "[lan] host_address = {ha}: only an interface the machine makes (create = true) is given an address; an \
                 existing one is configured by its owner"
            ));
        }
        let (ip, prefix, given) = match ha.read() {
            Ok(i) => (i.ip, i.prefix_len(), i.prefix.is_some()),
            Err(AddressFault::Ipv6) => return refuse(format!("[lan] host_address = {ha}: IPv4 only")),
            Err(_) => return refuse(format!("[lan] host_address = {ha}: an IPv4 address and prefix, e.g. \"10.99.0.1/24\"")),
        };
        if !given || prefix == 32 {
            return refuse(format!(
                "[lan] host_address = {ha}: give the prefix too, e.g. \"{ip}/24\" -- a lone address is a /32, and the host \
                 has no route to the system beside it"
            ));
        }
        let mask = u32::MAX.checked_shl(32 - prefix).unwrap_or(0);
        let network = u32::from(ip) & mask;
        let broadcast = network | !mask;
        if prefix < 31 && (u32::from(ip) == network || u32::from(ip) == broadcast) {
            return refuse(format!(
                "[lan] host_address = {ha}: the {} address of {}/{prefix}, no host's -- pick one between {} and {}",
                if u32::from(ip) == network { "network" } else { "broadcast" },
                Ipv4Addr::from(network),
                Ipv4Addr::from(network + 1),
                Ipv4Addr::from(broadcast - 1)
            ));
        }
    }
    if sec.create && sec.tap.is_none() {
        return refuse("[lan] create = true names no interface: set [lan] tap".to_string());
    }
    Ok(())
}

/// The adapter's address and where it came from: `[lan] mac` when the chassis names
/// one, else the system unique ID's ([`mac_from_unique_id`]), else [`DEFAULT_MAC`].
pub fn adapter_mac(declared: Option<&LanMac>, unique_id: Option<[u8; 6]>) -> Result<(Mac, String), EthernetError> {
    if let Some(declared) = declared {
        return Ok((*declared.read().map_err(EthernetError::clone)?, "declared".to_string()));
    }
    if let Some(mac) = mac_from_unique_id(unique_id) {
        let uid = unique_id.unwrap_or_default();
        return Ok((Mac(mac), format!("from the system unique ID {}", uid.iter().map(|b| format!("{b:02x}")).collect::<String>())));
    }
    Ok((parse_mac(DEFAULT_MAC)?, "the default: the service processor holds no system unique ID".to_string()))
}

/// A `[lan]` address as the host takes it.
pub fn host_address(a: &LanAddress) -> solstice_host::net::Address<'_> {
    solstice_host::net::Address { text: a.text(), read: a.read().ok().map(|i| (i.ip, i.prefix)) }
}

/// The TAP interface `name`, attached (it must exist) or made (it must not), a made one given
/// `host_address` -- the name checked first, the rest the host's (`solstice_host::net::tap`).
pub fn open_tap(name: &str, create: bool, address: Option<&LanAddress>) -> Result<Tap, TapError> {
    check_name(name).map_err(|e| TapError(e.0))?;
    solstice_host::net::tap::open(name, create, address.map(host_address).as_ref())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_mac_is_six_individual_bytes() {
        assert_eq!(parse_mac("02:00:35:27:23:01").unwrap(), Mac([2, 0, 0x35, 0x27, 0x23, 1]));
        assert_eq!(parse_mac("02:0A:35:27:23:01").unwrap().to_string(), "02:0a:35:27:23:01", "printed lower case");
        assert!(parse_mac("02:00:35:27:23").unwrap_err().0.contains("six hex bytes"));
        assert!(parse_mac("03:00:35:27:23:01").unwrap_err().0.contains("group"));
        assert!(parse_mac("00:00:00:00:00:00").unwrap_err().0.contains("all zero"));
        assert_eq!(format_mac(&mac_from_unique_id(Some([0x11, 0x11, 0x22, 0x22, 0x33, 0x33])).unwrap()), "12:11:22:22:33:33");
        assert_eq!(mac_from_unique_id(Some([0; 6])), None);
    }

    #[test]
    fn a_host_address_is_an_ipv4_interface_with_a_prefix() {
        let check = |tap: &'static str, create: bool, ha: &'static str| {
            let ha = (!ha.is_empty()).then(|| LanAddress::new(ha));
            check_section(&EthernetDeclaration { tap: (!tap.is_empty()).then_some(tap), create, host_address: ha.as_ref(), mac: None })
        };
        assert_eq!(check("sol0", true, "10.99.0.1/24"), Ok(()));
        let e = |ha: &'static str| check("sol0", true, ha).unwrap_err().0;
        assert!(e("10.99.0.1").contains("give the prefix too, e.g. \"10.99.0.1/24\""));
        assert!(e("10.99.0.0/24").contains("the network address of 10.99.0.0/24, no host's -- pick one between 10.99.0.1 and 10.99.0.254"));
        assert!(e("10.99.0.255/24").contains("the broadcast address"));
        assert!(e("fe80::1/64").ends_with("IPv4 only"));
        assert!(e("ten/24").contains("an IPv4 address and prefix"));
        assert!(check("sol0", false, "10.99.0.1/24").unwrap_err().0.contains("create = true"));
        assert!(check("", true, "").unwrap_err().0.contains("names no interface"));
        // a name is the host's to judge: its refusal, naming the field
        let long = "a".repeat(300);
        for name in ["sol0", "eth%d", "Ethernet 3", "", long.as_str()] {
            let host = solstice_host::net::tap::check_name(name).map_err(|why| format!("[lan] tap = {}: {why}", py_repr(name)));
            assert_eq!(check_name(name).map_err(|e| e.0), host, "{name:?}");
        }
        assert_eq!(check_name("sol0"), Ok(()));
    }

    #[test]
    fn the_adapters_address_is_the_declared_one_else_the_unique_ids_else_the_default() {
        use crate::chassis::{encode_asset, unique_id_of, Records, REFERENCE_MACHINE_TYPE};
        use solstice_environment::placement::{NV_PANEL, NV_SYSTEM};
        let uid = Some([0x01, 0x23, 0x45, 0x67, 0x89, 0xab]);
        // an address the chassis names always wins
        let declared = |text: &str| Some(LanMac::new(text));
        assert_eq!(adapter_mac(declared("02:12:34:56:78:9a").as_ref(), uid).unwrap(), (Mac([0x02, 0x12, 0x34, 0x56, 0x78, 0x9a]), "declared".to_string()));
        assert!(adapter_mac(declared("03:00:35:27:23:01").as_ref(), uid).is_err(), "a declared group address is refused, not replaced");
        // else the system unique ID's, the local bit set and the group bit clear
        assert_eq!(adapter_mac(None, uid).unwrap(), (Mac([0x02, 0x23, 0x45, 0x67, 0x89, 0xab]), "from the system unique ID 0123456789ab".to_string()));
        assert_eq!(adapter_mac(None, Some([0x4d, 0x5e, 0x6f, 0x70, 0x81, 0x92])).unwrap().0.to_string(), "4e:5e:6f:70:81:92");
        // else the default
        let (mac, how) = adapter_mac(None, None).unwrap();
        assert_eq!(mac, parse_mac(DEFAULT_MAC).unwrap());
        assert_eq!(how, "the default: the service processor holds no system unique ID");
        assert_eq!(adapter_mac(None, Some([0; 6])).unwrap().0, mac, "an all-zero ID is none");
        // the ID the boot reads: the store's system record, else the panel's copy, else none
        let rec = encode_asset("10-12345", "4d5e6f708192", REFERENCE_MACHINE_TYPE).unwrap();
        let store = |records: &[(u32, &Vec<u8>)]| -> Records { records.iter().map(|(t, r)| (*t, (*r).clone())).collect() };
        let want = Some([0x4d, 0x5e, 0x6f, 0x70, 0x81, 0x92]);
        assert_eq!(unique_id_of(&store(&[(NV_SYSTEM, &rec)])), want);
        assert_eq!(unique_id_of(&store(&[(NV_PANEL, &rec)])), want, "the panel's copy when the system record is missing");
        let no_id = encode_asset("10-12345", "", REFERENCE_MACHINE_TYPE).unwrap();
        assert_eq!(unique_id_of(&store(&[])), None);
        assert_eq!(unique_id_of(&store(&[(NV_SYSTEM, &no_id)])), None);
    }
}
