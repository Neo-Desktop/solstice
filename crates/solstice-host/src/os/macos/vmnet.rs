//! Apple's vmnet.framework, through a small C bridge for its block callbacks (`vmnet.c`,
//! which the crate's build script compiles on a Mac).

use std::ffi::{c_char, c_void, CStr, CString};
use std::fs::{File, OpenOptions, Permissions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::net::Ipv4Addr;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::ptr::NonNull;

use crate::net::vmnet::{Mode, OpenError, Request};
use crate::net::{padded, Address, EthernetPort};
use crate::os::abi::*;

/// The declaration's spelling of an address, or nothing.
fn spelled(a: Option<Address<'_>>) -> &str {
    a.map_or("", |a| a.text)
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Info {
    start: [c_char; 64],
    end: [c_char; 64],
    mask: [c_char; 64],
    host: [c_char; 64],
    mac: [c_char; 64],
    mtu: u64,
    status: i32,
}

impl Default for Info {
    fn default() -> Self {
        Self { start: [0; 64], end: [0; 64], mask: [0; 64], host: [0; 64], mac: [0; 64], mtu: 0, status: 0 }
    }
}

extern "C" {
    fn if_nametoindex(name: *const c_char) -> u32;
    fn solstice_vmnet_open(mode: i32, interface: *const c_char, network_id: *const c_char,
                          host: *const c_char, mask: *const c_char, end: *const c_char, info: *mut Info) -> *mut c_void;
    fn solstice_vmnet_read(handle: *mut c_void, bytes: *mut u8, capacity: usize, length: *mut usize) -> i32;
    fn solstice_vmnet_write(handle: *mut c_void, bytes: *const u8, length: usize) -> i32;
    fn solstice_vmnet_close(handle: *mut c_void);
}

fn value(bytes: &[c_char; 64]) -> String {
    // The C bridge always zero-fills the fixed-size result first.
    unsafe { CStr::from_ptr(bytes.as_ptr()) }.to_string_lossy().into_owned()
}

fn status_name(status: i32) -> &'static str {
    match status {
        VMNET_FAILURE => "vmnet failed",
        VMNET_MEM_FAILURE => "vmnet ran out of memory",
        VMNET_INVALID_ARGUMENT => "vmnet rejected the network settings",
        VMNET_SETUP_INCOMPLETE => "vmnet setup is incomplete",
        VMNET_INVALID_ACCESS | VMNET_NOT_AUTHORIZED => "vmnet access was denied",
        VMNET_PACKET_TOO_BIG => "vmnet packet is too large",
        VMNET_BUFFER_EXHAUSTED => "vmnet's packet buffer is full",
        VMNET_TOO_MANY_PACKETS => "vmnet refused the packet count",
        VMNET_SHARING_SERVICE_BUSY => "macOS network sharing is busy",
        _ => "vmnet returned an unknown error",
    }
}

fn failure(message: impl Into<String>) -> OpenError {
    OpenError { message: message.into(), permission: false, collision: false }
}

#[derive(Debug)]
struct AddressLease(File);

impl Drop for AddressLease {
    fn drop(&mut self) {
        // A child can still hold a duplicated descriptor; closing ours alone
        // would leave its inherited flock in place until the child exits.
        crate::fs::unlock(&self.0);
    }
}

// A host-wide advisory reservation for the address that the operator plans to
// configure in OS/400. Keep the inode, including after a run, so contenders
// cannot accidentally lock different files for the same address.
fn lease_path(ip: Ipv4Addr) -> String {
    format!("/var/tmp/solstice-vmnet-shared-ip-{ip}.lock")
}

fn open_lease(ip: Ipv4Addr) -> Result<File, OpenError> {
    let path = lease_path(ip);
    // O_NOFOLLOW: an untrusted symlink in a shared temp directory
    // must never become a file we truncate or write.
    let mut opts = OpenOptions::new();
    opts.read(true).write(true).create(true).mode(0o666).custom_flags(O_NOFOLLOW);
    let file = opts.open(&path).map_err(|e| failure(format!("cannot check shared-NAT address {ip}: {e}")))?;
    let meta = file.metadata().map_err(|e| failure(format!("cannot inspect {path}: {e}")))?;
    if !meta.is_file() || meta.nlink() != 1 {
        return Err(failure(format!("unsafe shared-NAT address reservation at {path}")));
    }
    // This file must also be accessible when one instance uses sudo and another
    // does not. The contents carry only a machine path and PID, no secrets.
    if meta.uid() == crate::user::euid() && meta.permissions().mode() & 0o666 != 0o666 {
        file.set_permissions(Permissions::from_mode(0o666))
            .map_err(|e| failure(format!("cannot share {path}: {e}")))?;
    }
    Ok(file)
}

fn available_candidate(config: &Request<'_>, current: Ipv4Addr) -> Option<Ipv4Addr> {
    let (host, prefix) = config.host_address?.interface()?;
    let end: Ipv4Addr = config.dhcp_end?.address()?;
    let mask = u32::MAX << (32 - prefix);
    let first = u32::from(end).checked_add(1)?.max((u32::from(host) & mask) + 1);
    let last = (u32::from(host) | !mask).checked_sub(1)?;
    if first > last { return None; }
    let count = last - first + 1;
    let start = u32::from(current).checked_sub(first)?;
    for offset in 1..=count.min(1024) {
        let next = ((u64::from(start) + u64::from(offset)) % u64::from(count)) as u32;
        let ip = Ipv4Addr::from(first + next);
        let path = lease_path(ip);
        let mut opts = OpenOptions::new();
        opts.read(true).custom_flags(O_NOFOLLOW);
        match opts.open(path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Some(ip),
            Ok(file) if crate::fs::lock_exclusive(&file) => return Some(ip),
            _ => {}
        }
    }
    None
}

fn reserve_shared_address(config: &Request<'_>) -> Result<AddressLease, OpenError> {
    let ip: Ipv4Addr = config.guest_address.and_then(|a| a.address()).ok_or_else(|| failure("invalid shared-NAT guest_address"))?;
    let mut file = open_lease(ip)?;
    if !crate::fs::lock_exclusive(&file) {
        let mut owner = String::new();
        let _ = file.read_to_string(&mut owner);
        let owner = owner.trim();
        let alternative = available_candidate(config, ip)
            .map_or_else(|| "no free candidate found".to_string(), |ip| format!("try {ip} in chassis.toml and OS/400 after checking other guests"));
        return Err(OpenError {
            message: format!("shared-NAT guest address {ip} is already reserved by {} ({alternative})", if owner.is_empty() { "another Solstice instance" } else { owner }),
            permission: false,
            collision: true,
        });
    }
    let mut lease = AddressLease(file);
    lease.0.set_len(0).map_err(|e| failure(format!("cannot update address reservation: {e}")))?;
    lease.0.seek(SeekFrom::Start(0)).map_err(|e| failure(format!("cannot update address reservation: {e}")))?;
    write!(lease.0, "{} (pid {})", config.machine.display(), std::process::id())
        .map_err(|e| failure(format!("cannot update address reservation: {e}")))?;
    Ok(lease)
}

/// A vmnet interface's full Ethernet frames. A quiet guest polls `recv`, as it
/// does for a wire without a host wake callback.
pub struct VmnetPort {
    handle: NonNull<c_void>,
    mode: Mode,
    ended: Option<String>,
    _lease: Option<AddressLease>,
}

pub(crate) fn open(config: &Request<'_>) -> Result<(Box<dyn EthernetPort>, String), OpenError> {
    VmnetPort::open(config).map(|(port, settings)| (Box::new(port) as Box<dyn EthernetPort>, settings))
}

impl VmnetPort {
    fn open(config: &Request<'_>) -> Result<(VmnetPort, String), OpenError> {
        let mode = match config.mode {
            Mode::HostOnly => VMNET_HOST_MODE,
            Mode::Shared => VMNET_SHARED_MODE,
            Mode::Bridged => VMNET_BRIDGED_MODE,
        };
        let (host, mask, end_address) = if mode == VMNET_BRIDGED_MODE {
            (String::new(), String::new(), String::new())
        } else {
            let (ip, prefix) = config.host_address.and_then(|a| a.interface())
                .ok_or_else(|| failure("invalid vmnet host_address"))?;
            let mask = u32::MAX << (32 - prefix);
            let end = if mode == VMNET_HOST_MODE { Ipv4Addr::from((u32::from(ip) | !mask) - 1).to_string() } else { spelled(config.dhcp_end).to_string() };
            (ip.to_string(), Ipv4Addr::from(mask).to_string(), end)
        };
        let input = |s: &str| CString::new(s).map_err(|_| failure("a vmnet setting contains a NUL byte"));
        let (interface, network_id, host, mask, end) = (
            input(config.interface.unwrap_or(""))?, input(config.network_id.unwrap_or(""))?, input(&host)?,
            input(&mask)?, input(&end_address)?,
        );
        if mode == VMNET_BRIDGED_MODE && unsafe { if_nametoindex(interface.as_ptr()) } == 0 {
            return Err(failure(format!("physical interface {} does not exist on this Mac", config.interface.unwrap_or(""))));
        }
        let lease = if mode == VMNET_SHARED_MODE { Some(reserve_shared_address(config)?) } else { None };
        let mut info = Info::default();
        let handle = unsafe {
            solstice_vmnet_open(mode, interface.as_ptr(), network_id.as_ptr(), host.as_ptr(), mask.as_ptr(), end.as_ptr(), &mut info)
        };
        let Some(handle) = NonNull::new(handle) else {
            let permission = matches!(info.status, VMNET_INVALID_ACCESS | VMNET_NOT_AUTHORIZED) || (info.status == VMNET_FAILURE && crate::user::euid() != 0);
            return Err(OpenError { message: format!("{} (status {})", status_name(info.status), info.status), permission, collision: false });
        };
        let changed_shared = mode == VMNET_SHARED_MODE && (
            (!value(&info.start).is_empty() && value(&info.start) != host.to_string_lossy())
            || (!value(&info.mask).is_empty() && value(&info.mask) != mask.to_string_lossy())
            || (!value(&info.end).is_empty() && value(&info.end) != end_address)
        );
        let changed_host = mode == VMNET_HOST_MODE && (
            (!value(&info.start).is_empty() && value(&info.start) != host.to_string_lossy())
            || (!value(&info.end).is_empty() && value(&info.end) != end_address)
            || (!value(&info.host).is_empty() && value(&info.host) != host.to_string_lossy())
            || (!value(&info.mask).is_empty() && value(&info.mask) != mask.to_string_lossy())
        );
        if changed_shared || changed_host {
            unsafe { solstice_vmnet_close(handle.as_ptr()) };
            return Err(failure("vmnet assigned different network settings than requested; the static OS/400 address would be wrong"));
        }
        let settings = match mode {
            VMNET_SHARED_MODE => format!("vmnet shared NAT; gateway {}, subnet mask {}, DHCP through {}; set OS/400 IP {}, mask {}, gateway {}, DNS {}",
                value(&info.start).if_empty(&host.to_string_lossy()), value(&info.mask).if_empty(&mask.to_string_lossy()),
                value(&info.end).if_empty(spelled(config.dhcp_end)), spelled(config.guest_address),
                mask.to_string_lossy(), host.to_string_lossy(), config.dns.map_or("as needed", |a| a.text)),
            VMNET_HOST_MODE => format!("vmnet host-only network {}; host {}, mask {}; no DHCP; set OS/400 IP {}, mask {}, no gateway, DNS {}",
                config.network_id.unwrap_or(""), spelled(config.host_address), mask.to_string_lossy(),
                spelled(config.guest_address), mask.to_string_lossy(), config.dns.map_or("none", |a| a.text)),
            _ => {
                let (guest, prefix) = config.guest_address.and_then(|a| a.interface()).expect("validated chassis");
                let mask = Ipv4Addr::from(u32::MAX << (32 - prefix));
                format!("vmnet bridged to {}; set OS/400 IP {}, mask {}, gateway {}, DNS {} on that physical network",
                    config.interface.unwrap_or(""), guest, mask,
                    config.gateway.map_or("none (local only)", |a| a.text),
                    config.dns.map_or("as needed", |a| a.text))
            },
        };
        Ok((VmnetPort { handle, mode: config.mode, ended: None, _lease: lease }, settings))
    }
}

trait IfEmpty<'a> {
    fn if_empty(self, fallback: &'a str) -> String;
}
impl<'a> IfEmpty<'a> for String {
    fn if_empty(self, fallback: &'a str) -> String {
        if self.is_empty() { fallback.to_string() } else { self }
    }
}

impl Drop for VmnetPort {
    fn drop(&mut self) {
        unsafe { solstice_vmnet_close(self.handle.as_ptr()) }
    }
}

impl EthernetPort for VmnetPort {
    fn send(&mut self, frame: &[u8]) -> Result<(), String> {
        let frame = padded(frame)?;
        let status = unsafe { solstice_vmnet_write(self.handle.as_ptr(), frame.as_ptr(), frame.len()) };
        if status == VMNET_SUCCESS { Ok(()) } else { Err(format!("vmnet {}: {} (status {status})", self.mode, status_name(status))) }
    }

    fn recv(&mut self) -> Option<Vec<u8>> {
        let mut frame = vec![0u8; 2048];
        let mut len = 0;
        let status = unsafe { solstice_vmnet_read(self.handle.as_ptr(), frame.as_mut_ptr(), frame.len(), &mut len) };
        if status != VMNET_SUCCESS {
            self.ended = Some(format!("vmnet {}: {} (status {status})", self.mode, status_name(status)));
            return None;
        }
        if len == 0 || len > frame.len() { return None; }
        frame.truncate(len);
        Some(frame)
    }

    fn describe(&self) -> String { format!("vmnet {}", self.mode) }
    fn ended(&self) -> Option<String> { self.ended.clone() }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::net::address;
    use std::path::Path;

    #[test]
    fn a_missing_bridge_interface_is_a_failure_not_a_permission_warning() {
        let config = Request {
            mode: Mode::Bridged,
            interface: Some("solstice-absent"),
            guest_address: Some(address("192.168.1.50/24")),
            ..Request::default()
        };
        let err = VmnetPort::open(&config).err().expect("no such physical interface");
        assert!(!err.permission);
        assert!(err.message.contains("does not exist"));
    }

    #[test]
    fn active_shared_address_is_named_and_never_reassigned() {
        let third = ((std::process::id() % 200) + 20) as u8;
        let ip = Ipv4Addr::new(198, 18, third, 150);
        let (host, end, guest) = (format!("198.18.{third}.1/24"), format!("198.18.{third}.100"), ip.to_string());
        let config = Request {
            mode: Mode::Shared,
            host_address: Some(address(&host)),
            dhcp_end: Some(address(&end)),
            guest_address: Some(address(&guest)),
            machine: Path::new("/test/first-machine"),
            ..Request::default()
        };
        let first = reserve_shared_address(&config).unwrap();
        let second = reserve_shared_address(&Request { machine: Path::new("/test/second-machine"), ..config }).unwrap_err();
        assert!(second.collision);
        assert!(second.message.contains("/test/first-machine"), "{}", second.message);
        assert!(second.message.contains(&format!("198.18.{third}.151")), "{}", second.message);
        let inherited = first.0.try_clone().unwrap();
        drop(first);
        // Like PR #44's session lock, the lease must release even while a
        // forked child still holds a copy of the open file description.
        let next = reserve_shared_address(&config).unwrap();
        drop(next);
        drop(inherited);
        std::fs::remove_file(lease_path(ip)).unwrap();
    }
}
