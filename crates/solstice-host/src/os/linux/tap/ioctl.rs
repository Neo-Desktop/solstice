//! The TUN/TAP driver (linux/if_tun.h), and an interface's address and state over a socket's
//! requests (linux/sockios.h).

use crate::os::abi::{AF_INET, IFF_NO_PI, IFF_TAP, IFF_UP, SIOCGIFFLAGS, SIOCSIFADDR, SIOCSIFFLAGS, SIOCSIFNETMASK, SOCK_DGRAM, TUNSETIFF};
use crate::os::unix::{ffi, os_error};
use std::os::raw::{c_ulong, c_void};

/// A step of giving a freshly made interface its address and bringing it up: the one that
/// failed, which [`configure_interface`] answers with its error.
#[derive(Debug)]
pub(super) enum ConfigureStep {
    Address,
    Up,
}

/// `struct ifreq`: the interface's name, then 24 bytes the request reads or writes.
fn ifreq(name: &str, payload: &[u8]) -> [u8; 40] {
    let mut req = [0u8; 40];
    for (i, b) in name.bytes().take(15).enumerate() {
        req[i] = b;
    }
    for (i, b) in payload.iter().take(24).enumerate() {
        req[16 + i] = *b;
    }
    req
}

/// Attach the TUN/TAP descriptor `fd` to the TAP interface `name` (made when it does not
/// exist), with no packet-information header.
pub(super) fn tun_set_iff(fd: i32, name: &str) -> std::io::Result<()> {
    let mut req = ifreq(name, &(IFF_TAP | IFF_NO_PI).to_ne_bytes());
    // SAFETY: `req` is a live 40-byte buffer laid out as `struct ifreq`, which the request
    // reads and may write within.
    if unsafe { ffi::ioctl(fd, TUNSETIFF as c_ulong, req.as_mut_ptr() as *mut c_void) } < 0 {
        return Err(os_error());
    }
    Ok(())
}

fn sockaddr_in(addr: [u8; 4]) -> [u8; 16] {
    let mut sa = [0u8; 16];
    sa[..2].copy_from_slice(&(AF_INET as u16).to_ne_bytes());
    sa[4..8].copy_from_slice(&addr);
    sa
}

/// Give the interface `name` the IPv4 address and mask, if any, and bring it up.
pub(super) fn configure_interface(name: &str, address: Option<([u8; 4], [u8; 4])>) -> Result<(), (ConfigureStep, std::io::Error)> {
    // SAFETY: the socket is ours to make and close; every request gets a live `ifreq`.
    unsafe {
        let s = ffi::socket(AF_INET, SOCK_DGRAM, 0);
        if s < 0 {
            return Err((ConfigureStep::Up, os_error()));
        }
        let request = |req: u64, payload: &[u8]| -> Result<[u8; 40], std::io::Error> {
            let mut r = ifreq(name, payload);
            if ffi::ioctl(s, req as c_ulong, r.as_mut_ptr() as *mut c_void) < 0 {
                return Err(os_error());
            }
            Ok(r)
        };
        let outcome = (|| {
            if let Some((ip, mask)) = address {
                request(SIOCSIFADDR, &sockaddr_in(ip)).map_err(|e| (ConfigureStep::Address, e))?;
                request(SIOCSIFNETMASK, &sockaddr_in(mask)).map_err(|e| (ConfigureStep::Address, e))?;
            }
            let got = request(SIOCGIFFLAGS, &[]).map_err(|e| (ConfigureStep::Up, e))?;
            let flags = u16::from_ne_bytes([got[16], got[17]]) | IFF_UP;
            request(SIOCSIFFLAGS, &flags.to_ne_bytes()).map_err(|e| (ConfigureStep::Up, e))?;
            Ok(())
        })();
        ffi::close(s);
        outcome
    }
}
