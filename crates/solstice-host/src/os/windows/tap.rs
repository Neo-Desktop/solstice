//! TAP-Windows6 (OpenVPN's NDIS 6 TAP driver, `tap0901`) as the wire: an adapter the host has,
//! named as the user named it, opened as `\\.\Global\{GUID}.tap`, its frames read and written
//! whole with overlapped I/O.  The driver and its adapters are made once, by an administrator
//! (docs/windows-networking.md); opening one needs no privilege.  What the host lacks -- the
//! driver, an adapter of the name -- is [`missing`]'s to say, with what to do.

use super::abi::*;
use crate::net::tap::{Tap, TapError};
use crate::net::{padded, Address, EthernetPort, Waker, NO_WIRE, TAP_QUEUE_MAX};
use std::ffi::c_void;
use std::fs::File;
use std::os::windows::io::{AsRawHandle, FromRawHandle};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, TrySendError};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

/// The folder of TAP-Windows6's release that holds this host's driver.
const DRIVER_FOLDER: &str = if cfg!(target_arch = "aarch64") {
    "arm64"
} else if cfg!(target_arch = "x86") {
    "i386"
} else {
    "amd64"
};

/// Where to get the driver, and how to make an adapter of `name` with it.
fn install_line(name: &str) -> String {
    format!(
        "install TAP-Windows6 (https://github.com/OpenVPN/tap-windows6/releases: dist.win10.zip; in an administrator's \
         PowerShell, `devcon.exe install OemVista.inf tap0901` from its {DRIVER_FOLDER} folder makes the driver and one \
         adapter), then name the adapter it made: `Rename-NetAdapter -Name <its name> -NewName {name}` (`Get-NetAdapter` \
         lists it, described as \"{TAP_DESCRIPTION}\"; docs/windows-networking.md)"
    )
}

/// One adapter of the host's: its friendly name, its GUID, its description, and its
/// `IF_OPER_STATUS`.
struct Adapter {
    name: String,
    guid: [u8; 16],
    description: String,
    status: u32,
}

impl Adapter {
    /// Up for the host: a TAP adapter is while it is open with its media connected.
    fn up(&self) -> bool {
        self.status == IF_OPER_STATUS_UP
    }
}

/// The wide string of at most [`IF_ROW_TEXT_UNITS`] units at `p`, to its NUL, as a `String`.
///
/// # Safety
/// `p` points to [`IF_ROW_TEXT_UNITS`] readable UTF-16 units.
unsafe fn wide(p: *const u8) -> String {
    let units: Vec<u16> = (0..IF_ROW_TEXT_UNITS)
        .map(|i| u16::from_le_bytes([*p.add(2 * i), *p.add(2 * i + 1)]))
        .take_while(|&u| u != 0)
        .collect();
    String::from_utf16_lossy(&units)
}

/// A GUID's 16 bytes as Windows writes it, `{XXXXXXXX-XXXX-XXXX-XXXX-XXXXXXXXXXXX}`: the first
/// three fields little-endian, the rest as they lie.
fn guid(b: &[u8]) -> String {
    let d1 = u32::from_le_bytes(b[0..4].try_into().unwrap());
    let d2 = u16::from_le_bytes([b[4], b[5]]);
    let d3 = u16::from_le_bytes([b[6], b[7]]);
    let tail: String = b[10..16].iter().map(|x| format!("{x:02X}")).collect();
    format!("{{{d1:08X}-{d2:04X}-{d3:04X}-{:02X}{:02X}-{tail}}}", b[8], b[9])
}

/// The host's adapters (`GetIfTable2`): every one, a bridge's members among them -- an
/// adapter bridged has no IP binding, and a lookup of IP's (`GetAdaptersAddresses`) misses
/// it.  Filter modules' interfaces, which stack on an adapter and share its description, are
/// not adapters.
fn adapters() -> Vec<Adapter> {
    let mut table: *mut u8 = std::ptr::null_mut();
    // SAFETY: the call points `table` at a table it allocated, freed below.
    if unsafe { GetIfTable2(&mut table) } != 0 || table.is_null() {
        return Vec::new();
    }
    let mut out = Vec::new();
    // SAFETY: a `MIB_IF_TABLE2`: its count, then that many rows of `IF_ROW_SIZE` from
    // `IF_TABLE_ROWS`, each within the table.
    unsafe {
        let count = *(table as *const u32) as usize;
        for i in 0..count {
            let row = table.add(IF_TABLE_ROWS + i * IF_ROW_SIZE);
            if *row.add(IF_ROW_FLAGS) & IF_FLAG_FILTER != 0 {
                continue;
            }
            out.push(Adapter {
                guid: std::slice::from_raw_parts(row.add(IF_ROW_GUID), 16).try_into().unwrap(),
                description: wide(row.add(IF_ROW_DESCRIPTION)),
                name: wide(row.add(IF_ROW_ALIAS)),
                status: (row.add(IF_ROW_OPER_STATUS) as *const u32).read_unaligned(),
            });
        }
        FreeMibTable(table as *mut c_void);
    }
    out
}

fn taps() -> Vec<Adapter> {
    adapters().into_iter().filter(|a| a.description.starts_with(TAP_DESCRIPTION)).collect()
}

/// The adapter of `taps` named `name`, or why there is none -- no TAP-Windows6, no adapter of
/// that name -- and what to do.  An adapter that is up is open in another program: it is not
/// the one suggested for renaming.
fn find<'a>(taps: &'a [Adapter], name: &str) -> Result<&'a Adapter, String> {
    if taps.is_empty() {
        return Err(format!("this host has no TAP-Windows6 adapter -- {}", install_line(name)));
    }
    if let Some(a) = taps.iter().find(|a| a.name.eq_ignore_ascii_case(name)) {
        return Ok(a);
    }
    let names: Vec<String> = taps.iter().map(|a| format!("{:?}", a.name)).collect();
    let rename = match taps.iter().find(|a| !a.up()) {
        Some(free) => format!(
            "name one {name} (in an administrator's PowerShell: `Rename-NetAdapter -Name {:?} -NewName {name}`), or set \
             [lan] tap to one of them",
            free.name
        ),
        None => "each is open in another program".to_string(),
    };
    Err(format!(
        "no TAP-Windows6 adapter is named {name:?} (this host's: {}) -- {rename}; another adapter is made with \
         `devcon.exe install OemVista.inf tap0901` (docs/windows-networking.md)",
        names.join(", ")
    ))
}

/// Why this host cannot carry a TAP interface `name`, and what to do; `None` when it has one.
pub(crate) fn missing(name: &str) -> Option<String> {
    find(&taps(), name).err()
}

/// Windows' shared NAT (WinNAT), host-only network and bridge are set up once around a TAP
/// adapter (docs/windows-networking.md): a mode opens one.
pub(crate) const CARRIES_MODES: bool = true;

/// A TAP adapter is named as Windows names a network adapter.
pub(crate) const NAMES: crate::net::tap::Names = crate::net::tap::Names::Adapter;

pub(crate) fn exists(name: &str) -> bool {
    taps().iter().any(|a| a.name.eq_ignore_ascii_case(name))
}

/// A TAP-Windows6 adapter is up for the host while it is open with its media connected.
pub(crate) fn is_up(name: &str) -> bool {
    taps().iter().any(|a| a.up() && a.name.eq_ignore_ascii_case(name))
}

/// An event for overlapped calls, one at a time, manual reset, closed when it drops.  Each
/// call resets it as it begins.
struct Event(Handle);

impl Event {
    fn new() -> std::io::Result<Event> {
        // SAFETY: no memory of ours; a null name is an unnamed event.
        let h = unsafe { CreateEventW(std::ptr::null_mut(), 1, 0, std::ptr::null()) };
        if h.is_null() {
            return Err(std::io::Error::last_os_error());
        }
        Ok(Event(h))
    }
}

// SAFETY: an event handle is the process's, usable from any thread.
unsafe impl Send for Event {}

impl Drop for Event {
    fn drop(&mut self) {
        // SAFETY: the event is ours.
        unsafe { CloseHandle(self.0) };
    }
}

/// An `OVERLAPPED` for a call signalling `event`.
fn overlapped_on(event: &Event) -> Overlapped {
    // SAFETY: `OVERLAPPED` is integers and a handle, for which all zeroes is a value.
    let mut o: Overlapped = unsafe { std::mem::zeroed() };
    o.event = event.0;
    o
}

/// An overlapped call on `h` signalling `event`, waited for: what it transferred.
fn overlapped(h: Handle, event: &Event, call: impl FnOnce(*mut Overlapped) -> Bool) -> std::io::Result<u32> {
    let mut o = Box::new(overlapped_on(event));
    if call(&mut *o) == 0 {
        // SAFETY: no memory of ours.
        let e = unsafe { GetLastError() };
        if e != ERROR_IO_PENDING {
            return Err(std::io::Error::from_raw_os_error(e as i32));
        }
    }
    let mut n = 0;
    // SAFETY: the call above was given `o`, which lives until it completes (waited for here).
    if unsafe { GetOverlappedResult(h, &mut *o, &mut n, 1) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(n)
}

/// Tell the adapter its cable is in (1) or out (0).
fn set_media(h: Handle, event: &Event, connected: bool) -> std::io::Result<()> {
    let status: u32 = u32::from(connected);
    let mut out: u32 = 0;
    overlapped(h, event, |o| {
        // SAFETY: the in and out buffers live through the call, which `overlapped` waits for.
        unsafe { DeviceIoControl(h, TAP_WIN_IOCTL_SET_MEDIA_STATUS, &status as *const u32 as *const c_void, 4, &mut out as *mut u32 as *mut c_void, 4, std::ptr::null_mut(), o) }
    })
    .map(|_| ())
}

fn strerror(e: &std::io::Error) -> String {
    let text = e.to_string();
    match text.rfind(" (os error ") {
        Some(at) => text[..at].to_string(),
        None => text,
    }
}

/// Why the adapter `name` listed could not be opened, and what to do.  TAP-Windows6 lets one
/// handle have an adapter: another open is refused with ERROR_GEN_FAILURE.
fn unopened(name: &str, e: &std::io::Error) -> String {
    match e.raw_os_error() {
        Some(ERROR_ACCESS_DENIED) | Some(ERROR_SHARING_VIOLATION) | Some(ERROR_GEN_FAILURE) => {
            "another program has it open (an OpenVPN connection, another machine) -- a TAP adapter carries one \
             program's frames: stop that one, or give this machine an adapter of its own"
                .to_string()
        }
        Some(ERROR_FILE_NOT_FOUND) => format!("the adapter is disabled -- enable it (`Enable-NetAdapter -Name {name}`)"),
        _ => format!("it cannot be opened ({})", strerror(e)),
    }
}

pub(crate) fn open(name: &str, create: bool, _address: Option<&Address<'_>>) -> Result<Tap, TapError> {
    if create {
        return Err(TapError(format!(
            "tap {name}: Windows makes no TAP adapter for a run -- make it once (in an administrator's PowerShell: \
             `devcon.exe install OemVista.inf tap0901`, then `Rename-NetAdapter`), give it its address there, and set \
             [lan] create = false (docs/windows-networking.md){NO_WIRE}"
        )));
    }
    let taps = taps();
    let adapter = find(&taps, name).map_err(|why| TapError(format!("tap {name}: {why}{NO_WIRE}")))?;
    let path: Vec<u16> = format!("\\\\.\\Global\\{}.tap", guid(&adapter.guid)).encode_utf16().chain([0]).collect();
    // SAFETY: a NUL-terminated wide path; the handle is ours, owned by the File made of it.
    let h = unsafe { CreateFileW(path.as_ptr(), GENERIC_READ | GENERIC_WRITE, 0, std::ptr::null_mut(), OPEN_EXISTING, FILE_ATTRIBUTE_SYSTEM | FILE_FLAG_OVERLAPPED, std::ptr::null_mut()) };
    if h as isize == INVALID_HANDLE_VALUE {
        let why = unopened(name, &std::io::Error::last_os_error());
        return Err(TapError(format!("tap {name}: {why}{NO_WIRE}")));
    }
    // SAFETY: a handle just opened, owned by nothing else.
    let file = unsafe { File::from_raw_handle(h) };
    Event::new()
        .and_then(|event| set_media(h, &event, true))
        .map_err(|e| TapError(format!("tap {name}: opened, but its link cannot be brought up ({}){NO_WIRE}", strerror(&e))))?;
    Ok(Tap { name: adapter.name.clone(), created: false, file: Some(file) })
}

pub(crate) fn port(name: &str, file: File, waker: Waker) -> std::io::Result<Box<dyn EthernetPort>> {
    Ok(Box::new(TapPort::new(name, file, Some(waker))?))
}

/// The adapter's port: a reader thread takes each frame the host sends into a queue the port
/// takes from; the port writes what it sends.
struct TapPort {
    name: String,
    file: Arc<File>,
    frames: Receiver<Vec<u8>>,
    overflowed: Arc<AtomicU64>,
    stop: Arc<AtomicBool>,
    reader: Option<JoinHandle<()>>,
    /// The writes' event (the reads' is the reader's).
    written: Event,
    wakes: bool,
    ended: Arc<Mutex<Option<String>>>,
}

/// The longest frame the adapter hands over, with room to spare.
const READ_MAX: usize = 2048;

impl TapPort {
    fn new(name: &str, file: File, waker: Option<Waker>) -> std::io::Result<TapPort> {
        let file = Arc::new(file);
        let (written, read) = (Event::new()?, Event::new()?);
        let (tx, frames) = mpsc::sync_channel(TAP_QUEUE_MAX);
        let (stop, overflowed, ended) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicU64::new(0)), Arc::new(Mutex::new(None)));
        let wakes = waker.is_some();
        let (f, s, o, e) = (Arc::clone(&file), Arc::clone(&stop), Arc::clone(&overflowed), Arc::clone(&ended));
        let reader = std::thread::Builder::new().name(format!("tap {name}")).spawn(move || {
            let h = f.as_raw_handle();
            let mut ov = Box::new(overlapped_on(&read));
            let why = 'reading: loop {
                // between frames too: frames that come faster than the wait below never let it pass
                if s.load(Ordering::Relaxed) {
                    return;
                }
                *ov = overlapped_on(&read);
                let mut buf = vec![0u8; READ_MAX];
                // SAFETY: `buf` and `ov` live until the read completes or is cancelled and
                // waited for, below.
                let started = unsafe { ReadFile(h, buf.as_mut_ptr() as *mut c_void, READ_MAX as u32, std::ptr::null_mut(), &mut *ov) };
                // SAFETY: no memory of ours.
                if started == 0 && unsafe { GetLastError() } != ERROR_IO_PENDING {
                    break format!("read error: {}", std::io::Error::last_os_error());
                }
                // the read is pending: wait for a frame, looking at `stop` now and then
                loop {
                    // SAFETY: the reads' event, live through the thread.
                    let waited = unsafe { WaitForSingleObject(read.0, 50) };
                    if waited == WAIT_OBJECT_0 {
                        break;
                    }
                    let failed = (waited != WAIT_TIMEOUT).then(std::io::Error::last_os_error);
                    if failed.is_some() || s.load(Ordering::Relaxed) {
                        // SAFETY: the read is ours; it is waited for before `buf` goes.
                        unsafe {
                            CancelIoEx(h, &mut *ov);
                            let mut n = 0;
                            GetOverlappedResult(h, &mut *ov, &mut n, 1);
                        }
                        match failed {
                            Some(err) => break 'reading format!("read error: {err}"),
                            None => return,
                        }
                    }
                }
                let mut n = 0;
                // SAFETY: the read has completed (its event is set).
                if unsafe { GetOverlappedResult(h, &mut *ov, &mut n, 0) } == 0 {
                    let err = std::io::Error::last_os_error();
                    if err.raw_os_error() == Some(ERROR_OPERATION_ABORTED as i32) && s.load(Ordering::Relaxed) {
                        return;
                    }
                    break format!("read error: {err}");
                }
                buf.truncate(n as usize);
                match tx.try_send(buf) {
                    Ok(()) => {
                        if let Some(w) = &waker {
                            w();
                        }
                    }
                    Err(TrySendError::Full(_)) => {
                        o.fetch_add(1, Ordering::Relaxed);
                    }
                    Err(TrySendError::Disconnected(_)) => return,
                }
            };
            *e.lock().unwrap_or_else(|p| p.into_inner()) = Some(why);
        })?;
        Ok(TapPort { name: name.to_string(), file, frames, overflowed, stop, reader: Some(reader), written, wakes, ended })
    }
}

impl Drop for TapPort {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(r) = self.reader.take() {
            let _ = r.join();
        }
        let _ = set_media(self.file.as_raw_handle(), &self.written, false);
    }
}

impl EthernetPort for TapPort {
    fn send(&mut self, frame: &[u8]) -> Result<(), String> {
        let frame = padded(frame)?;
        let h = self.file.as_raw_handle();
        overlapped(h, &self.written, |o| {
            // SAFETY: `frame` lives through the write, which `overlapped` waits for.
            unsafe { WriteFile(h, frame.as_ptr() as *const c_void, frame.len() as u32, std::ptr::null_mut(), o) }
        })
        .map(|_| ())
        .map_err(|e| format!("tap {}: write error: {e}", self.name))
    }

    fn recv(&mut self) -> Option<Vec<u8>> {
        self.frames.try_recv().ok()
    }

    fn overflowed(&self) -> u64 {
        self.overflowed.load(Ordering::Relaxed)
    }

    fn describe(&self) -> String {
        format!("tap {}", self.name)
    }

    fn wakes(&self) -> bool {
        self.wakes
    }

    fn ended(&self) -> Option<String> {
        self.ended.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    const GUEST_MAC: [u8; 6] = [0x02, 0x00, 0x35, 0x27, 0x23, 0x99];

    #[test]
    fn a_guid_is_written_as_windows_writes_it() {
        // {4D36E972-E325-11CE-BFC1-08002BE10318}, the network adapters' class, as it lies in memory
        let b = [0x72, 0xe9, 0x36, 0x4d, 0x25, 0xe3, 0xce, 0x11, 0xbf, 0xc1, 0x08, 0x00, 0x2b, 0xe1, 0x03, 0x18];
        assert_eq!(guid(&b), "{4D36E972-E325-11CE-BFC1-08002BE10318}");
    }

    fn tap(name: &str, up: bool) -> Adapter {
        Adapter { name: name.into(), guid: [0; 16], description: TAP_DESCRIPTION.into(), status: if up { IF_OPER_STATUS_UP } else { 2 } }
    }

    #[test]
    fn an_adapter_is_found_by_name_or_its_lack_said_with_what_to_do() {
        let none = find(&[], "solstice0").err().unwrap();
        assert!(none.starts_with("this host has no TAP-Windows6 adapter -- install TAP-Windows6"), "{none}");
        assert!(none.contains(&format!("from its {DRIVER_FOLDER} folder")) && none.contains("-NewName solstice0"), "{none}");
        let taps = [tap("OpenVPN TAP", true), tap("Local Area Connection 3", false), tap("Solstice0", false)];
        assert_eq!(find(&taps, "solstice0").unwrap().name, "Solstice0");
        let other = find(&taps[..2], "solstice0").err().unwrap();
        assert!(other.starts_with("no TAP-Windows6 adapter is named \"solstice0\" (this host's: \"OpenVPN TAP\", \"Local Area Connection 3\")"), "{other}");
        // the adapter suggested is one no program has open
        assert!(other.contains("`Rename-NetAdapter -Name \"Local Area Connection 3\" -NewName solstice0`"), "{other}");
        let held = find(&taps[..1], "solstice0").err().unwrap();
        assert!(held.contains("-- each is open in another program; another adapter is made with `devcon.exe"), "{held}");
        assert!(!held.contains("Rename-NetAdapter"), "{held}");
    }

    #[test]
    fn a_run_makes_no_adapter() {
        let refused = open("solstice0", true, None).unwrap_err().0;
        assert!(refused.starts_with("tap solstice0: Windows makes no TAP adapter for a run") && refused.contains("[lan] create = false"), "{refused}");
        assert!(refused.ends_with(NO_WIRE), "{refused}");
    }

    #[test]
    fn an_adapter_unopened_is_named_held_disabled_or_failed() {
        let why = |code| unopened("solstice0", &std::io::Error::from_raw_os_error(code));
        for held in [ERROR_ACCESS_DENIED, ERROR_SHARING_VIOLATION, ERROR_GEN_FAILURE] {
            assert!(why(held).starts_with("another program has it open"), "{held}: {}", why(held));
        }
        assert_eq!(why(ERROR_FILE_NOT_FOUND), "the adapter is disabled -- enable it (`Enable-NetAdapter -Name solstice0`)");
        let other = why(87);
        assert!(other.starts_with("it cannot be opened (") && !other.contains("os error"), "{other}");
    }

    /// The rows are read at the offsets Windows lays them out at: each adapter's GUID names, to
    /// Windows, the interface whose alias was read beside it; its texts are whole UTF-16, and its
    /// status one of `IF_OPER_STATUS`'s (1 up to 7).
    #[test]
    fn the_adapters_are_read_as_windows_lays_their_rows_out() {
        let all = adapters();
        assert!(!all.is_empty());
        for a in &all {
            let mut luid = 0u64;
            let mut alias = [0u16; IF_ROW_TEXT_UNITS];
            // SAFETY: a live GUID's 16 bytes, a live NET_LUID, and a buffer of the length passed.
            let found = unsafe {
                ConvertInterfaceGuidToLuid(a.guid.as_ptr(), &mut luid) == 0 && ConvertInterfaceLuidToAlias(&luid, alias.as_mut_ptr(), alias.len()) == 0
            };
            assert!(found, "{}: no interface", guid(&a.guid));
            let alias = String::from_utf16(&alias[..alias.iter().position(|&u| u == 0).unwrap()]).unwrap();
            assert_eq!(a.name, alias, "{}", guid(&a.guid));
            assert!(!a.name.is_empty() && !a.name.contains(char::REPLACEMENT_CHARACTER), "{:?}", a.name);
            assert!(!a.description.contains(char::REPLACEMENT_CHARACTER), "{:?}", a.description);
            assert!((1..=7).contains(&a.status), "{}: status {}", a.name, a.status);
        }
    }

    fn checksum(bytes: &[u8]) -> u16 {
        let mut sum: u32 = bytes.chunks(2).map(|c| u32::from(u16::from_be_bytes([c[0], *c.get(1).unwrap_or(&0)]))).sum();
        while sum > 0xffff {
            sum = (sum & 0xffff) + (sum >> 16);
        }
        !(sum as u16)
    }

    /// The next frame the port took of EtherType `ethertype` that `matches`, within five seconds.
    fn frame(port: &mut TapPort, ethertype: u16, matches: impl Fn(&[u8]) -> bool) -> Option<Vec<u8>> {
        frame_within(port, ethertype, Duration::from_secs(5), matches)
    }

    /// The same, within `wait`.
    fn frame_within(port: &mut TapPort, ethertype: u16, wait: Duration, matches: impl Fn(&[u8]) -> bool) -> Option<Vec<u8>> {
        let t0 = Instant::now();
        while t0.elapsed() < wait {
            match port.recv() {
                Some(f) if f.len() >= 14 && u16::from_be_bytes([f[12], f[13]]) == ethertype && matches(&f) => return Some(f),
                Some(_) => {}
                None => std::thread::sleep(Duration::from_millis(5)),
            }
        }
        None
    }

    /// An adapter set up as docs/windows-networking.md has it -- named by SOLSTICE_TEST_TAP
    /// (solstice0), the host at SOLSTICE_TEST_HOST (192.168.108.1, the docs' shared network) on
    /// its /24 -- answers the guest's ARP for the host (host-only), and with Windows' NAT set up
    /// for that network, an echo to
    /// SOLSTICE_TEST_PING (1.1.1.1) through the host comes back (shared).  Bridged, the host is
    /// the network's gateway and SOLSTICE_TEST_GUEST a free address on it (else the host's
    /// network's .2).  Needs that setup, so it runs only when asked (--ignored).
    #[test]
    #[ignore]
    fn a_tap_adapter_set_up_answers_the_guest_and_nats_its_echo() {
        let name = std::env::var("SOLSTICE_TEST_TAP").unwrap_or_else(|_| "solstice0".into());
        let host: std::net::Ipv4Addr = std::env::var("SOLSTICE_TEST_HOST").unwrap_or_else(|_| "192.168.108.1".into()).parse().unwrap();
        let o = host.octets();
        let guest = match std::env::var("SOLSTICE_TEST_GUEST") {
            Ok(g) => g.parse().unwrap(),
            Err(_) => std::net::Ipv4Addr::new(o[0], o[1], o[2], 2),
        };
        assert_eq!(missing(&name), None);
        let mut tap = open(&name, false, None).unwrap();
        let t0 = Instant::now();
        while !is_up(&name) {
            assert!(t0.elapsed() < Duration::from_secs(2), "the adapter is up once opened");
            std::thread::sleep(Duration::from_millis(10));
        }
        let mut port = TapPort::new(&name, tap.file.take().unwrap(), None).unwrap();
        // ARP: who has the host, tell the guest
        let mut arp = vec![0xff; 6];
        arp.extend_from_slice(&GUEST_MAC);
        arp.extend_from_slice(&[0x08, 0x06, 0, 1, 0x08, 0, 6, 4, 0, 1]);
        arp.extend_from_slice(&GUEST_MAC);
        arp.extend_from_slice(&guest.octets());
        arp.extend_from_slice(&[0; 6]);
        arp.extend_from_slice(&host.octets());
        // asked again each second, as a guest's stack does: the host answers once its address on
        // the adapter, just brought up, is settled -- or, the adapter a bridge's member, once the
        // bridge forwards on the port just up, some seconds later
        let t0 = Instant::now();
        let mut reply = None;
        for _ in 0..45 {
            port.send(&arp).unwrap();
            reply = frame_within(&mut port, 0x0806, Duration::from_secs(1), |f| f[20..22] == [0, 2] && f[28..32] == host.octets());
            if reply.is_some() {
                break;
            }
        }
        let reply = reply.expect("the host answers the guest's ARP");
        let host_mac: [u8; 6] = reply[22..28].try_into().unwrap();
        eprintln!("ARP: {host} is at {host_mac:02x?}, {:?} after the request", t0.elapsed());
        // ICMP echo to the far address, through the host as the gateway
        let far: std::net::Ipv4Addr = std::env::var("SOLSTICE_TEST_PING").unwrap_or_else(|_| "1.1.1.1".into()).parse().unwrap();
        let mut icmp = vec![8, 0, 0, 0, 0x53, 0x4f, 0, 1];
        icmp.extend_from_slice(b"solstice");
        let c = checksum(&icmp);
        icmp[2..4].copy_from_slice(&c.to_be_bytes());
        let mut ip = vec![0x45, 0, 0, 0, 0x12, 0x34, 0, 0, 64, 1, 0, 0];
        ip.extend_from_slice(&guest.octets());
        ip.extend_from_slice(&far.octets());
        let total = (ip.len() + icmp.len()) as u16;
        ip[2..4].copy_from_slice(&total.to_be_bytes());
        let c = checksum(&ip);
        ip[10..12].copy_from_slice(&c.to_be_bytes());
        let mut echo = host_mac.to_vec();
        echo.extend_from_slice(&GUEST_MAC);
        echo.extend_from_slice(&[0x08, 0x00]);
        echo.extend_from_slice(&ip);
        echo.extend_from_slice(&icmp);
        let t0 = Instant::now();
        let mut answered = None;
        for _ in 0..3 {
            port.send(&echo).unwrap();
            // the host may ask who the guest is before it answers
            let got = frame(&mut port, 0x0800, |f| f[23] == 1 && f[26..30] == far.octets() && f[34] == 0);
            if got.is_some() {
                answered = got;
                break;
            }
            if let Some(ask) = frame(&mut port, 0x0806, |f| f[20..22] == [0, 1] && f[38..42] == guest.octets()) {
                let mut tell = ask[6..12].to_vec();
                tell.extend_from_slice(&GUEST_MAC);
                tell.extend_from_slice(&[0x08, 0x06, 0, 1, 0x08, 0, 6, 4, 0, 2]);
                tell.extend_from_slice(&GUEST_MAC);
                tell.extend_from_slice(&guest.octets());
                tell.extend_from_slice(&ask[22..32]);
                port.send(&tell).unwrap();
            }
        }
        assert!(answered.is_some(), "{far} answers the guest's echo through {host}");
        eprintln!("echo: {far} answered through {host} in {:?}", t0.elapsed());
    }
}
