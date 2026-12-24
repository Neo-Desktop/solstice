//! Linux's TUN/TAP driver as the wire: an interface attached or made, and every way that
//! fails told in words -- what failed, why, and what to do -- from what the kernel answered and
//! what `/sys/class/net` and `/proc` say of the interface and its holders.  The numbers here
//! (errors, interface flags) are Linux's.

mod ioctl;
pub(crate) mod port;

use crate::net::tap::{Tap, TapError};
use crate::net::{Address, EthernetPort, Waker, NO_WIRE};
use crate::os::unix::fd::set_nonblocking;
use crate::os::abi::{EACCES, EADDRINUSE, EBUSY, EEXIST, EINVAL, ENODEV, ENOENT, ENOTTY, ENXIO, EPERM, IFF_MULTI_QUEUE, IFF_TAP, IFF_UP};
use ioctl::ConfigureStep;
use std::fs::File;
use std::os::unix::io::AsRawFd;
use std::path::Path;

pub const TUN_DEVICE: &str = "/dev/net/tun";
pub const SYS_NET: &str = "/sys/class/net";

/// Linux's networks around a TAP interface are the user's own (a bridge, a route): a mode is
/// vmnet's, not a TAP interface's.
pub(crate) const CARRIES_MODES: bool = false;

/// An interface is named as the kernel takes it.
pub(crate) const NAMES: crate::net::tap::Names = crate::net::tap::Names::Kernel;

/// Linux's TUN/TAP refusals say what is missing themselves, when the interface is opened.
pub(crate) fn missing(_name: &str) -> Option<String> {
    None
}

pub(crate) fn exists(name: &str) -> bool {
    exists_in(Path::new(SYS_NET), name)
}

/// [`exists`] under the interface listing `net` (`/sys/class/net` on a Linux host).
fn exists_in(net: &Path, name: &str) -> bool {
    net.join(name).is_dir()
}

fn user() -> String {
    crate::user::login().or_else(|| crate::user::user_name(crate::user::euid())).unwrap_or_else(|| "$USER".to_string())
}

/// The interface's sysfs attribute `leaf` under the listing `net`, stripped, or `None`: absent
/// or unreadable.
fn sysfs(net: &Path, name: &str, leaf: &str) -> Option<String> {
    std::fs::read_to_string(net.join(name).join(leaf)).ok().map(|t| t.trim().to_string())
}

fn number(text: Option<String>, radix: u32) -> Option<i64> {
    let t = text?;
    let t = t.trim();
    let digits = if radix == 16 { t.trim_start_matches("0x").trim_start_matches("0X") } else { t };
    i64::from_str_radix(digits, radix).ok()
}

fn user_name(uid: u32) -> String {
    crate::user::user_name(uid).map_or_else(|| format!("uid {uid}"), |n| format!("{n} (uid {uid})"))
}

fn group_name(gid: u32) -> String {
    crate::user::group_name(gid).map_or_else(|| format!("gid {gid}"), |n| format!("{n} (gid {gid})"))
}

/// What the interface `name` is, as sysfs says: "tap", "tun", or another kind's words ("a
/// bridge", "a network interface of another kind"); `None` when sysfs does not say.
fn kind(net: &Path, name: &str) -> Option<String> {
    if let Some(flags) = number(sysfs(net, name, "tun_flags"), 16) {
        return Some(if flags as u32 & IFF_TAP as u32 != 0 { "tap" } else { "tun" }.to_string());
    }
    if !exists_in(net, name) {
        return None;
    }
    if net.join(name).join("bridge").is_dir() {
        return Some("a bridge".to_string());
    }
    for line in sysfs(net, name, "uevent").unwrap_or_default().lines() {
        if let Some(devtype) = line.strip_prefix("DEVTYPE=") {
            return Some(format!("a {devtype} interface"));
        }
    }
    Some("a network interface of another kind".to_string())
}

/// The processes this user can see that hold the TUN/TAP interface `name` open: "pid N
/// (command)", from each descriptor's fdinfo under `proc` (`/proc`: "iff: <name>").
fn holders(proc: &Path, name: &str) -> Vec<String> {
    let mut found = Vec::new();
    let Ok(procs) = std::fs::read_dir(proc) else { return found };
    let want = format!("iff:\t{name}");
    for entry in procs.flatten() {
        let pid = entry.file_name().to_string_lossy().to_string();
        if !pid.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let Ok(fds) = std::fs::read_dir(entry.path().join("fdinfo")) else { continue };
        for fd in fds.flatten() {
            let Ok(info) = std::fs::read_to_string(fd.path()) else { continue };
            if info.lines().any(|l| l == want) {
                let comm = std::fs::read_to_string(entry.path().join("comm")).map_or("?".to_string(), |c| c.trim().to_string());
                found.push(format!("pid {pid} ({comm})"));
                break;
            }
        }
    }
    found
}

/// A name to suggest for a TAP interface of the machine's own: the first solN that is
/// neither `name` nor an interface already.
fn free_name(net: &Path, name: &str) -> String {
    let mut n = 0;
    while format!("sol{n}") == name || exists_in(net, &format!("sol{n}")) {
        n += 1;
    }
    format!("sol{n}")
}

fn remake(name: &str, user: &str) -> String {
    format!("sudo ip link delete {name}; sudo ip tuntap add dev {name} mode tap user {user}; sudo ip link set {name} up")
}

fn driver_mismatch(name: &str) -> TapError {
    TapError(format!(
        "tap {name}: {TUN_DEVICE} does not take the TUN/TAP request (Inappropriate ioctl for device): the device there is not \
         the kernel's TUN/TAP driver -- it should be the character device 10, 200 (ls -l {TUN_DEVICE}; sudo mknod {TUN_DEVICE} c \
         10 200 if it is not), with the driver loaded (sudo modprobe tun){NO_WIRE}"
    ))
}

/// The error's words without the number the standard library adds: "Permission denied".
fn strerror(e: &std::io::Error) -> String {
    let text = e.to_string();
    match text.rfind(" (os error ") {
        Some(at) => text[..at].to_string(),
        None => text,
    }
}

/// The refusal for an attached interface whose descriptor cannot be made non-blocking.
fn explain_unusable(name: &str, e: &std::io::Error) -> TapError {
    TapError(format!("tap {name}: opened, but cannot use it ({}){NO_WIRE}", strerror(e)))
}

/// The refusal for /dev/net/tun failing to open with `e`.
fn explain_open(name: &str, e: &std::io::Error) -> TapError {
    let why = match e.raw_os_error() {
        Some(ENOENT) => format!(
            "{TUN_DEVICE} does not exist: this host's kernel has no TUN/TAP driver loaded -- load it (sudo modprobe tun; a \
             kernel built without CONFIG_TUN has none to load); in a container, pass the device in (docker run --device \
             /dev/net/tun --cap-add NET_ADMIN)"
        ),
        Some(ENODEV) | Some(ENXIO) => format!("{TUN_DEVICE} is there but no driver answers it: the tun module is not loaded -- load it (sudo modprobe tun)"),
        Some(EACCES) => format!(
            "{TUN_DEVICE} is not open to this user (it is normally mode 0666, crw-rw-rw-) -- open it to everyone (sudo chmod \
             0666 {TUN_DEVICE}); the kernel still lets a user attach only to the TAP interfaces that are theirs"
        ),
        Some(EPERM) => format!(
            "opening {TUN_DEVICE} is not permitted here (a container's device rules?) -- pass the device in (docker run --device \
             /dev/net/tun --cap-add NET_ADMIN)"
        ),
        _ => format!("{TUN_DEVICE} cannot be opened ({}) -- load the TUN/TAP driver (sudo modprobe tun)", strerror(e)),
    };
    TapError(format!("tap {name}: {why}{NO_WIRE}"))
}

/// The refusal for TUNSETIFF failing with `e` on the existing interface `name`.
fn explain_attach(name: &str, e: &std::io::Error, user: &str) -> TapError {
    explain_attach_in(Path::new(SYS_NET), Path::new("/proc"), name, e, user)
}

/// [`explain_attach`] with the interface listing at `net` and the processes at `proc`.
fn explain_attach_in(net: &Path, proc: &Path, name: &str, e: &std::io::Error, user: &str) -> TapError {
    let kind = kind(net, name);
    match e.raw_os_error() {
        Some(ENOTTY) => driver_mismatch(name),
        Some(EINVAL) => {
            let why = match kind.as_deref() {
                Some("tun") => format!(
                    "a TUN interface -- it carries IP packets, and the port's wire is a TAP interface, which carries Ethernet \
                     frames: make it again as a TAP ({})",
                    remake(name, user)
                ),
                Some("tap") if (number(sysfs(net, name, "tun_flags"), 16).unwrap_or(0) as u32) & IFF_MULTI_QUEUE as u32 != 0 => format!(
                    "a multi-queue TAP interface, and the port opens a single queue -- make it again without multi_queue ({})",
                    remake(name, user)
                ),
                Some("tap") => format!("the kernel will not attach this TAP interface ({}) -- make it again ({})", strerror(e), remake(name, user)),
                other => {
                    let new = free_name(net, name);
                    let join = if other == Some("a bridge") {
                        format!("add it to the bridge (sudo ip link set {new} master {name})")
                    } else {
                        format!("bridge or route it to {name}'s network")
                    };
                    format!(
                        "{}, and the port's wire is a TAP interface of its own -- make one (sudo ip tuntap add dev {new} mode tap \
                         user {user}; sudo ip link set {new} up), set [lan] tap to it, and {join}",
                        match other {
                            None => "not a TAP interface".to_string(),
                            Some(what) => format!("{what}, not a TAP interface"),
                        }
                    )
                }
            };
            TapError(format!("tap {name}: {why}{NO_WIRE}"))
        }
        Some(EPERM) | Some(EACCES) => {
            let owner = number(sysfs(net, name, "owner"), 10);
            let group = number(sysfs(net, name, "group"), 10);
            let euid = crate::user::euid() as i64;
            let mut groups: Vec<i64> = crate::user::groups().into_iter().map(i64::from).collect();
            groups.push(crate::user::egid() as i64);
            let why = match (owner, group) {
                (Some(o), _) if o >= 0 && o != euid => format!(
                    "it belongs to {}, not to {user}, and attaching to another user's TAP interface needs CAP_NET_ADMIN -- make \
                     it this user's (sudo ip tuntap del dev {name} mode tap; sudo ip tuntap add dev {name} mode tap user {user}; \
                     sudo ip link set {name} up), or run the machine as its owner",
                    user_name(o as u32)
                ),
                (_, Some(g)) if g >= 0 && !groups.contains(&g) => format!(
                    "it is open to the group {} only, and {user} is not in it -- make it this user's (sudo ip tuntap del dev \
                     {name} mode tap; sudo ip tuntap add dev {name} mode tap user {user}), or add the user to the group",
                    group_name(g as u32)
                ),
                (None, _) => format!(
                    "cannot attach ({}): it is another user's -- make it this user's (sudo ip tuntap del dev {name} mode tap; \
                     sudo ip tuntap add dev {name} mode tap user {user})",
                    strerror(e)
                ),
                _ => format!(
                    "it is this user's to attach to, and the host refused it anyway ({}): a security policy (SELinux, AppArmor, a \
                     container's) forbids it -- allow this program TUN/TAP devices, or run it outside that policy",
                    strerror(e)
                ),
            };
            TapError(format!("tap {name}: {why}{NO_WIRE}"))
        }
        Some(EBUSY) => {
            let held = holders(proc, name);
            let who = if held.is_empty() { "another process has it open: another machine, a VM or a VPN".to_string() } else { format!("{} has it open", held.join(", ")) };
            let new = free_name(net, name);
            TapError(format!(
                "tap {name}: in use: {who}, and a TAP interface carries one reader's frames -- stop that one, or give this machine \
                 an interface of its own (sudo ip tuntap add dev {new} mode tap user {user}; sudo ip link set {new} up) and set \
                 [lan] tap to it{NO_WIRE}"
            ))
        }
        _ => TapError(format!(
            "tap {name}: cannot attach ({}) -- is it a TAP interface this user owns? ({}){NO_WIRE}",
            strerror(e),
            remake(name, user)
        )),
    }
}

/// The refusal for TUNSETIFF failing with `e` when it makes the interface `name` (to have the
/// host address `host_address`).
fn explain_create(name: &str, e: &std::io::Error, user: &str, host_address: Option<&Address<'_>>) -> TapError {
    match e.raw_os_error() {
        Some(ENOTTY) => driver_mismatch(name),
        Some(EPERM) | Some(EACCES) => TapError(format!(
            "tap {name}: cannot make it: making an interface needs CAP_NET_ADMIN, and this run does not have it -- make it once, \
             and the machine attaches to it with no privilege (sudo ip tuntap add dev {name} mode tap user {user}; sudo ip link \
             set {name} up; then set [lan] create = false{}), or give the run CAP_NET_ADMIN (running.md, A network for the \
             system: the capsh line){NO_WIRE}",
            match host_address {
                None => String::new(),
                Some(host_address) => {
                    format!(" and, in place of [lan] host_address, give the host its address: sudo ip addr add {} dev {name}", host_address.text)
                }
            }
        )),
        _ => TapError(format!(
            "tap {name}: cannot make it ({}) -- make it once instead (sudo ip tuntap add dev {name} mode tap user {user}; sudo ip \
             link set {name} up) and set [lan] create = false{NO_WIRE}",
            strerror(e)
        )),
    }
}

/// Give a freshly made interface its address, if any, and bring it up.  Names the step that
/// failed.
fn configure(name: &str, host_address: Option<&Address<'_>>) -> Result<(), TapError> {
    let address = match host_address {
        None => None,
        Some(host_address) => {
            let (ip, prefix) = host_address.interface().ok_or_else(|| TapError(format!("tap {name}: {} is not an IPv4 address and prefix", host_address.text)))?;
            let mask = u32::MAX.checked_shl(32 - prefix).unwrap_or(0);
            Some((ip.octets(), mask.to_be_bytes()))
        }
    };
    ioctl::configure_interface(name, address).map_err(|(step, e)| explain_configure(name, host_address, step, &e))
}

/// The refusal for a made interface's configuration failing at `step` with `e`.
fn explain_configure(name: &str, host_address: Option<&Address<'_>>, step: ConfigureStep, e: &std::io::Error) -> TapError {
    let ip = host_address.and_then(|a| a.read).map(|(ip, _)| ip.to_string()).unwrap_or_default();
    let host_address = host_address.map_or("", |a| a.text);
    match step {
        ConfigureStep::Address => {
            let hint = if matches!(e.raw_os_error(), Some(EEXIST) | Some(EADDRINUSE)) {
                format!("another interface holds it (ip -4 addr show to {ip}): pick another [lan] host_address")
            } else {
                format!("setting it by hand says why (sudo ip addr add {host_address} dev {name})")
            };
            TapError(format!(
                "tap {name}: made, but cannot give it the address {host_address} ({}) -- {hint}; the interface is removed again",
                strerror(e)
            ))
        }
        ConfigureStep::Up => TapError(format!(
            "tap {name}: made, but cannot bring it up ({}) -- bringing it up by hand says why (sudo ip link set {name} up); the \
             interface is removed again",
            strerror(e)
        )),
    }
}

pub(crate) fn is_up(name: &str) -> bool {
    number(sysfs(Path::new(SYS_NET), name, "flags"), 16).is_some_and(|f| f as u32 & IFF_UP as u32 != 0)
}

/// What the interface listing `net` says before the device is opened: a made interface's name
/// is free, an attached one's is there.  Without the listing (no sysfs) the kernel's answer to
/// TUNSETIFF is the only word on the interface.
fn before_open(net: &Path, name: &str, create: bool, user: &str) -> Result<(), TapError> {
    let listed = net.is_dir();
    if create && listed && exists_in(net, name) {
        return Err(TapError(format!(
            "tap {name}: an interface of that name exists already -- the machine makes only one of its own; attach to it with \
             [lan] create = false, or pick another name"
        )));
    }
    if !create && listed && !exists_in(net, name) {
        return Err(TapError(format!(
            "tap {name}: no such interface -- make it once (sudo ip tuntap add dev {name} mode tap user {user}; sudo ip link set \
             {name} up) or let the machine make it for each run ([lan] create = true, which needs CAP_NET_ADMIN){NO_WIRE}"
        )));
    }
    Ok(())
}

pub(crate) fn open(name: &str, create: bool, host_address: Option<&Address<'_>>) -> Result<Tap, TapError> {
    let user = user();
    before_open(Path::new(SYS_NET), name, create, &user)?;
    // a descriptor that fails below is closed as `file` drops: a made interface goes with it
    let file = std::fs::OpenOptions::new().read(true).write(true).open(TUN_DEVICE).map_err(|e| explain_open(name, &e))?;
    let fd = file.as_raw_fd();
    if let Err(e) = ioctl::tun_set_iff(fd, name) {
        return Err(if create { explain_create(name, &e, &user, host_address) } else { explain_attach(name, &e, &user) });
    }
    if create {
        configure(name, host_address)?;
    }
    // the port's reader polls, so it can stop at release
    set_nonblocking(fd).map_err(|e| explain_unusable(name, &e))?;
    Ok(Tap { name: name.to_string(), created: create, file: Some(file) })
}

pub(crate) fn port(name: &str, file: File, waker: Waker) -> std::io::Result<Box<dyn EthernetPort>> {
    Ok(Box::new(port::TapPort::with_waker(name, file, waker)?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::net::address;
    use crate::os::abi::EIO;

    // -- every way the TAP interface fails is one plain message ---------------------------

    fn os(errno: i32) -> std::io::Error {
        std::io::Error::from_raw_os_error(errno)
    }

    /// A host's interface listing and process table, as files: `net/<iface>/<attribute>` and
    /// `proc/<pid>/{comm, fdinfo/<fd>}`.
    struct Host {
        root: std::path::PathBuf,
    }

    impl Host {
        fn new(name: &str) -> Host {
            let root = std::env::temp_dir().join(format!("solstice-tapfail-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            std::fs::create_dir_all(root.join("net")).unwrap();
            Host { root }
        }

        fn net(&self) -> std::path::PathBuf {
            self.root.join("net")
        }

        fn iface(&self, name: &str, attrs: &[(&str, &str)]) {
            let d = self.net().join(name);
            std::fs::create_dir_all(&d).unwrap();
            for (k, v) in attrs {
                if *k == "bridge" {
                    std::fs::create_dir_all(d.join("bridge")).unwrap();
                } else {
                    std::fs::write(d.join(k), format!("{v}\n")).unwrap();
                }
            }
        }

        fn holder(&self, pid: &str, comm: &str, iff: Option<&str>) {
            let d = self.root.join("proc").join(pid);
            std::fs::create_dir_all(d.join("fdinfo")).unwrap();
            std::fs::write(d.join("comm"), format!("{comm}\n")).unwrap();
            let info = format!("pos:\t0\nflags:\t02\n{}", iff.map_or(String::new(), |i| format!("iff:\t{i}\n")));
            std::fs::write(d.join("fdinfo").join("5"), info).unwrap();
        }

        fn attach(&self, name: &str, errno: i32) -> String {
            explain_attach_in(&self.net(), &self.root.join("proc"), name, &os(errno), "op").0
        }
    }

    impl Drop for Host {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    fn an_interface_that_cannot_be_made_non_blocking_is_refused_with_the_cause() {
        let msg = explain_unusable("sol0", &os(EIO)).0;
        assert!(msg.starts_with("tap sol0: opened, but cannot use it (Input/output error)") && msg.ends_with(NO_WIRE), "{msg}");
    }

    #[test]
    fn the_tun_device_failing_to_open_names_the_driver_and_the_fix() {
        for (errno, words) in [
            (ENOENT, "/dev/net/tun does not exist: this host's kernel has no TUN/TAP driver loaded -- load it (sudo modprobe tun"),
            (ENODEV, "no driver answers it: the tun module is not loaded -- load it (sudo modprobe tun)"),
            (ENXIO, "sudo modprobe tun"),
            (EACCES, "not open to this user (it is normally mode 0666, crw-rw-rw-) -- open it to everyone (sudo chmod 0666 /dev/net/tun)"),
            (EPERM, "docker run --device /dev/net/tun --cap-add NET_ADMIN"),
            (EIO, "/dev/net/tun cannot be opened (Input/output error)"),
        ] {
            let msg = explain_open("sol0", &os(errno)).0;
            assert!(msg.starts_with("tap sol0: ") && msg.contains(words) && msg.ends_with(NO_WIRE), "{errno}: {msg}");
        }
    }

    #[test]
    fn no_such_interface_says_how_to_make_it_and_without_a_listing_the_kernel_decides() {
        let host = Host::new("listing");
        let msg = before_open(&host.net(), "sol0", false, "op").unwrap_err().0;
        assert!(msg.contains("no such interface -- make it once (sudo ip tuntap add dev sol0 mode tap user op; sudo ip link set sol0 up)"), "{msg}");
        assert!(msg.ends_with(NO_WIRE));
        assert!(before_open(&host.net(), "sol0", true, "op").is_ok());
        host.iface("sol0", &[("tun_flags", "0x1002")]);
        assert!(before_open(&host.net(), "sol0", true, "op").unwrap_err().0.contains("an interface of that name exists already"));
        assert!(before_open(&host.net(), "sol0", false, "op").is_ok());
        let absent = host.root.join("absent");
        assert!(before_open(&absent, "sol0", false, "op").is_ok() && before_open(&absent, "sol0", true, "op").is_ok());
        // ... and the kernel's EINVAL there is told as "not a TAP interface"
        let msg = explain_attach_in(&absent, &absent, "sol0", &os(EINVAL), "op").0;
        assert!(msg.contains("tap sol0: not a TAP interface"), "{msg}");
    }

    #[test]
    fn a_tun_a_multi_queue_tap_a_bridge_and_another_kind_are_each_told_what_to_do() {
        let host = Host::new("kinds");
        host.iface("sol0", &[("tun_flags", "0x1801"), ("owner", "1000"), ("group", "-1")]);
        let msg = host.attach("sol0", EINVAL);
        assert!(msg.contains("tap sol0: a TUN interface -- it carries IP packets"), "{msg}");
        assert!(msg.contains("sudo ip link delete sol0; sudo ip tuntap add dev sol0 mode tap user op"), "{msg}");
        host.iface("sol0", &[("tun_flags", "0x1902")]);
        assert!(host.attach("sol0", EINVAL).contains("a multi-queue TAP interface, and the port opens a single queue"));
        host.iface("br0", &[("bridge", "")]);
        let msg = host.attach("br0", EINVAL);
        assert!(msg.contains("tap br0: a bridge, not a TAP interface"), "{msg}");
        assert!(msg.contains("set [lan] tap to it, and add it to the bridge (sudo ip link set sol1 master br0)"), "{msg}");
        host.iface("eth0", &[("uevent", "INTERFACE=eth0")]);
        assert!(host.attach("eth0", EINVAL).contains("tap eth0: a network interface of another kind, not a TAP interface"));
        host.iface("wlan0", &[("uevent", "DEVTYPE=wlan\nINTERFACE=wlan0")]);
        assert!(host.attach("wlan0", EINVAL).contains("tap wlan0: a wlan interface, not a TAP interface"));
    }

    #[test]
    fn a_tap_that_is_not_this_users_names_its_owner_its_group_or_the_policy() {
        let host = Host::new("owner");
        let other = crate::user::euid() + 1;
        host.iface("sol0", &[("tun_flags", "0x1802"), ("owner", &other.to_string()), ("group", "-1")]);
        let msg = host.attach("sol0", EPERM);
        assert!(msg.contains("tap sol0: it belongs to ") && msg.contains(&format!("uid {other}")), "{msg}");
        assert!(msg.contains("attaching to another user's TAP interface needs CAP_NET_ADMIN"));
        assert!(msg.contains("sudo ip tuntap del dev sol0 mode tap; sudo ip tuntap add dev sol0 mode tap user op"));
        let gid = crate::user::groups().into_iter().chain([crate::user::egid()]).max().unwrap() + 1;
        host.iface("sol0", &[("owner", "-1"), ("group", &gid.to_string())]);
        assert!(host.attach("sol0", EPERM).contains("is open to the group "));
        host.iface("sol0", &[("owner", &crate::user::euid().to_string()), ("group", "-1")]);
        assert!(host.attach("sol0", EPERM).contains("a security policy (SELinux, AppArmor, a container's)"));
    }

    #[test]
    fn a_tap_in_use_names_the_process_holding_it() {
        let host = Host::new("busy");
        host.iface("sol0", &[("tun_flags", "0x1002"), ("owner", "-1"), ("group", "-1")]);
        host.holder("4242", "qemu-system-ppc", Some("sol0"));
        let msg = host.attach("sol0", EBUSY);
        assert!(msg.contains("tap sol0: in use: pid 4242 (qemu-system-ppc) has it open"), "{msg}");
        assert!(
            msg.contains("give this machine an interface of its own (sudo ip tuntap add dev sol1 mode tap user op; sudo ip link set sol1 up)")
                && msg.ends_with(NO_WIRE),
            "not sol0: it is taken -- {msg}"
        );
        let _ = std::fs::remove_dir_all(host.root.join("proc"));
        assert!(host.attach("sol0", EBUSY).contains("another process has it open: another machine, a VM or a VPN"));
    }

    #[test]
    fn the_holders_are_found_by_their_fdinfo() {
        let host = Host::new("holders");
        host.holder("11", "qemu", Some("sol0"));
        host.holder("12", "vpn", Some("sol00"));
        host.holder("13", "sh", None);
        std::fs::create_dir_all(host.root.join("proc").join("self")).unwrap();
        assert_eq!(holders(&host.root.join("proc"), "sol0"), ["pid 11 (qemu)"]);
        assert!(holders(&host.root.join("none"), "sol0").is_empty());
    }

    #[test]
    fn a_request_the_device_does_not_take_is_a_driver_mismatch() {
        let host = Host::new("enotty");
        host.iface("sol0", &[]);
        for msg in [host.attach("sol0", ENOTTY), explain_create("sol0", &os(ENOTTY), "op", None).0] {
            assert!(msg.contains("does not take the TUN/TAP request") && msg.contains("sudo modprobe tun"), "{msg}");
        }
    }

    #[test]
    fn making_without_cap_net_admin_says_make_it_once_or_give_the_capability() {
        let msg = explain_create("sol0", &os(EPERM), "op", Some(&address("10.99.0.1/24"))).0;
        assert!(msg.starts_with("tap sol0: cannot make it: making an interface needs CAP_NET_ADMIN, and this run does not have it"), "{msg}");
        assert!(msg.contains("sudo ip tuntap add dev sol0 mode tap user op; sudo ip link set sol0 up; then set [lan] create = false"), "{msg}");
        assert!(msg.contains("set [lan] create = false and, in place of [lan] host_address, give the host its address: sudo ip addr add 10.99.0.1/24 dev sol0)"), "{msg}");
        assert!(msg.contains("the capsh line") && msg.ends_with(NO_WIRE));
        assert!(!explain_create("sol0", &os(EPERM), "op", None).0.contains("host_address"));
    }

    #[test]
    fn an_address_the_host_will_not_take_and_an_interface_that_will_not_come_up_are_named() {
        let msg = explain_configure("sol0", Some(&address("10.99.0.1/24")), ConfigureStep::Address, &os(EEXIST)).0;
        assert!(
            msg.contains("made, but cannot give it the address 10.99.0.1/24 (File exists) -- another interface holds it (ip -4 addr show to 10.99.0.1): pick another [lan] host_address; the interface is removed again"),
            "{msg}"
        );
        assert!(msg.contains("the interface is removed again"));
        let msg = explain_configure("sol0", None, ConfigureStep::Up, &os(ENODEV)).0;
        assert!(msg.contains("made, but cannot bring it up") && msg.contains("sudo ip link set sol0 up"), "{msg}");
    }

    #[test]
    fn a_host_address_that_is_no_ipv4_address_is_refused_before_the_interface_is_touched() {
        for text in ["10.99.0.x/24", "fe80::1/64", ""] {
            let msg = configure("sol0", Some(&address(text))).unwrap_err().0;
            assert_eq!(msg, format!("tap sol0: {text} is not an IPv4 address and prefix"));
        }
    }
}
