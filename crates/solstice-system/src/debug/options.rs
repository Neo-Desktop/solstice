//! The run's debugger as the machine file's `[debug]` table declares it, validated: where the
//! endpoints listen (the loopback address unless `allow_remote`), what a client may do, the
//! token file and the checkpoints' directory.  [`check`] is what the declaration refuses by
//! itself (`config` validates it); [`options`] adds what the host's files refuse, at power-on.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};

use super::DebugAccess;
use crate::config::DebugSection;

/// The debugger a run has.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DebugOptions {
    pub gdb_listen: Option<SocketAddr>,
    pub api_listen: Option<SocketAddr>,
    /// Pause before the first instruction of the run's first IPL until a client attaches: what
    /// an attach with a pause between IPLs asks of the next IPL, given here by the tests'
    /// harness, which has no standby.
    #[cfg(test)]
    pub wait_for_client: bool,
    pub access: DebugAccess,
    /// Where the native API's token is kept besides the session's `debug.token` (read when the
    /// file exists, written when it does not).
    pub token_file: Option<PathBuf>,
    /// Where checkpoints and their disk overlays are kept.
    pub checkpoint_dir: Option<PathBuf>,
    /// What becomes of the disk writes the overlays hold when the run ends.
    pub disk_writes: DiskWrites,
    pub allow_remote: bool,
}

/// What becomes of the guest's disk writes under the checkpoints' copy-on-write overlays when
/// the run ends.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum DiskWrites {
    /// Removed with the overlays: the DASD images keep what they held at the first checkpoint
    /// save.
    #[default]
    Discard,
    /// Folded into the same DASD images: the disks as the run left them.
    Keep,
    /// Written as a new machine directory there: its declaration, the service processor's store
    /// and the disks as the run left them; the machine's own images are not changed.
    New(PathBuf),
}

impl DiskWrites {
    /// The key's value: `discard`, `keep` or `new`.
    pub fn name(&self) -> &'static str {
        match self {
            DiskWrites::Discard => "discard",
            DiskWrites::Keep => "keep",
            DiskWrites::New(_) => "new",
        }
    }

    /// The policy `name` names, `to` the new machine directory `new` writes.
    pub fn parse(name: &str, to: Option<&Path>) -> Result<DiskWrites, String> {
        match (name, to) {
            ("discard", None) => Ok(DiskWrites::Discard),
            ("keep", None) => Ok(DiskWrites::Keep),
            ("new", Some(dir)) if !dir.as_os_str().is_empty() => Ok(DiskWrites::New(dir.to_path_buf())),
            ("new", _) => Err("disk_writes = \"new\" writes a new machine directory: name it (disk_writes_to)".to_string()),
            ("discard" | "keep", Some(_)) => Err(format!("disk_writes = {name:?}: a directory to write to is for \"new\" only")),
            (other, _) => Err(format!("disk_writes = {other:?}: discard, keep or new")),
        }
    }

    /// Why the policy cannot be followed: `new` writes a directory that is not there yet or is
    /// empty, and neither policy but `discard` has anything to keep without checkpoints.
    pub fn refusal(&self, checkpoint_dir: Option<&Path>) -> Option<String> {
        if *self != DiskWrites::Discard && checkpoint_dir.is_none() {
            return Some(format!("disk_writes = {:?}: the disk writes are the checkpoints' overlays' -- name a checkpoints directory too", self.name()));
        }
        let DiskWrites::New(dir) = self else { return None };
        match std::fs::read_dir(dir) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => Some(format!("disk_writes_to {}: {e}", dir.display())),
            Ok(entries) => {
                let mut entries = entries;
                entries.next().map(|_| format!("disk_writes_to {}: the directory is not empty; the new machine directory is written into an empty one", dir.display()))
            }
        }
    }

    /// The banner's words, when the writes are not discarded.
    pub fn describe(&self) -> Option<String> {
        match self {
            DiskWrites::Discard => None,
            DiskWrites::Keep => Some("disk writes under the overlays folded into the DASD images at the run's end".to_string()),
            DiskWrites::New(dir) => Some(format!("disk writes under the overlays written as a new machine directory {} at the run's end", dir.display())),
        }
    }
}

impl DebugOptions {
    /// Options with the native endpoint on `127.0.0.1:0` and checkpoint access: what a test drives.
    #[cfg(test)]
    pub fn loopback() -> DebugOptions {
        DebugOptions {
            gdb_listen: None,
            api_listen: Some(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0)),
            wait_for_client: false,
            access: DebugAccess::Checkpoint,
            token_file: None,
            checkpoint_dir: None,
            disk_writes: DiskWrites::Discard,
            allow_remote: false,
        }
    }

    /// Whether the first IPL's first instruction waits for a client (the tests' harness only).
    pub(crate) fn waits_for_client(&self) -> bool {
        #[cfg(test)]
        return self.wait_for_client;
        #[cfg(not(test))]
        false
    }

    /// The banner's line.
    pub fn describe(&self) -> String {
        let at = |a: &Option<SocketAddr>| a.map_or("off".to_string(), |a| a.to_string());
        format!(
            "debugger: gdb {} api {} access {}{}{}{}",
            at(&self.gdb_listen),
            at(&self.api_listen),
            self.access.name(),
            if self.allow_remote { ", remote clients allowed" } else { "" },
            self.checkpoint_dir.as_ref().map_or(String::new(), |d| format!(", checkpoints in {}", d.display())),
            self.disk_writes.describe().map_or(String::new(), |d| format!(", {d}")),
        )
    }
}

/// An endpoint's address: `HOST:PORT`, `[V6]:PORT`, or `localhost:PORT`.
pub fn parse_endpoint(text: &str) -> Option<SocketAddr> {
    if let Ok(a) = text.parse::<SocketAddr>() {
        return Some(a);
    }
    let port = text.strip_prefix("localhost:")?.parse::<u16>().ok()?;
    Some(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port))
}

/// The endpoints `[debug]` names, or the refusal naming its key: each a loopback address
/// unless `allow_remote`, and not one address twice; a token file only beside the native
/// endpoint; checkpoints only with access to them; `disk_writes` one of its three, `new` with
/// the directory it writes and the others without, and `keep` or `new` only with checkpoints.
/// With neither endpoint the run has no debugger, whatever the other keys say, and nothing
/// else is checked.
pub fn check(s: &DebugSection) -> Result<(Option<SocketAddr>, Option<SocketAddr>), String> {
    let endpoint = |key: &str, text: &str| -> Result<Option<SocketAddr>, String> {
        if text.is_empty() {
            return Ok(None);
        }
        let addr = parse_endpoint(text).ok_or_else(|| format!("[debug] {key} = {}: want \"ADDRESS:PORT\" (\"127.0.0.1:0\" for any free port), or \"\" for none", quoted(text)))?;
        if !addr.ip().is_loopback() && !s.allow_remote {
            return Err(format!(
                "[debug] {key} = {}: not a loopback address -- a debugger reads, and can change, all of guest memory; bind it \
                 beyond the loopback address only with allow_remote = true, and reach it through a trusted tunnel (the GDB \
                 remote protocol has no authentication)",
                quoted(text)
            ));
        }
        Ok(Some(addr))
    };
    let gdb = endpoint("gdb_listen", &s.gdb_listen)?;
    let api = endpoint("api_listen", &s.api_listen)?;
    if gdb.is_none() && api.is_none() {
        return Ok((None, None));
    }
    if let (Some(g), Some(a)) = (gdb, api) {
        if g == a && g.port() != 0 {
            return Err(format!("[debug] gdb_listen and api_listen = \"{g}\": the two endpoints cannot share an address"));
        }
    }
    if !s.token_file.is_empty() && api.is_none() {
        return Err("[debug] token_file: the token is the native API's -- set api_listen too".to_string());
    }
    if !s.checkpoints.is_empty() && s.access == DebugAccess::Read {
        return Err(format!(
            "[debug] checkpoints = {}: access = \"read\" takes no checkpoint -- set access = \"checkpoint\" (or \"write\")",
            quoted(&s.checkpoints)
        ));
    }
    let policy = disk_writes(s, Path::new(""))?;
    if policy != DiskWrites::Discard && s.checkpoints.is_empty() {
        return Err(format!(
            "[debug] disk_writes = {}: the disk writes kept are the checkpoints' overlays' -- name a checkpoints directory too",
            quoted(policy.name())
        ));
    }
    Ok((gdb, api))
}

/// `disk_writes` and `disk_writes_to` as a policy, the directory relative to `base`; or the
/// refusal naming the key.
fn disk_writes(s: &DebugSection, base: &Path) -> Result<DiskWrites, String> {
    let to = (!s.disk_writes_to.is_empty()).then(|| crate::config::resolve(&s.disk_writes_to, base));
    DiskWrites::parse(&s.disk_writes, to.as_deref()).map_err(|why| format!("[debug] {why}"))
}

/// The run's debugger, `None` when `[debug]` names no endpoint (the run has none, and costs
/// nothing for it); or the refusal: [`check`]'s, a token file that is not its owner's alone, a
/// file where the checkpoints' directory goes, a `disk_writes_to` directory that is not empty.
/// Paths are relative to `base`, the machine file's directory.
pub fn options(s: &DebugSection, base: &Path) -> Result<Option<DebugOptions>, String> {
    let (gdb_listen, api_listen) = check(s)?;
    if gdb_listen.is_none() && api_listen.is_none() {
        return Ok(None);
    }
    let token_file = match s.token_file.as_str() {
        "" => None,
        path => {
            let p = crate::config::resolve(path, base);
            check_token_file(&p).map_err(|why| format!("[debug] token_file = {}: {why}", quoted(path)))?;
            Some(p)
        }
    };
    let checkpoint_dir = match s.checkpoints.as_str() {
        "" => None,
        dir => {
            let p = crate::config::resolve(dir, base);
            if p.exists() && !p.is_dir() {
                return Err(format!("[debug] checkpoints = {}: there is a file there, not a directory", quoted(dir)));
            }
            Some(p)
        }
    };
    let disk_writes = disk_writes(s, base)?;
    if let Some(why) = disk_writes.refusal(checkpoint_dir.as_deref()) {
        return Err(format!("[debug] {why}"));
    }
    Ok(Some(DebugOptions {
        gdb_listen,
        api_listen,
        #[cfg(test)]
        wait_for_client: false,
        access: s.access,
        token_file,
        checkpoint_dir,
        disk_writes,
        allow_remote: s.allow_remote,
    }))
}

/// The CISC machine's debugger endpoint, `console_listen`, `None` when it names none; or the
/// refusal naming its key: a loopback address unless `allow_remote`, and first commands only
/// with an endpoint to serve them.
pub fn console(s: &DebugSection) -> Result<Option<SocketAddr>, String> {
    if s.console_listen.is_empty() {
        if !s.console_commands.is_empty() {
            return Err("[debug] console_commands: the commands are the debugger's -- set console_listen too".to_string());
        }
        return Ok(None);
    }
    let text = &s.console_listen;
    let addr = parse_endpoint(text).ok_or_else(|| format!("[debug] console_listen = {}: want \"ADDRESS:PORT\", or \"\" for none", quoted(text)))?;
    if !addr.ip().is_loopback() && !s.allow_remote {
        return Err(format!(
            "[debug] console_listen = {}: not a loopback address -- a debugger reads, and can change, all of guest memory, and \
             its command line has no authentication; bind it beyond the loopback address only with allow_remote = true, and \
             reach it through a trusted tunnel",
            quoted(text)
        ));
    }
    Ok(Some(addr))
}

/// Where the postmortem debugger listens when `console_listen` names no endpoint: any free
/// port on the loopback, named in the session's `console.port`
/// ([`super::discovery::CONSOLE_PORT_FILE`]), so runs side by side never contend for one.
pub const POSTMORTEM_LISTEN: &str = "127.0.0.1:0";

/// The endpoint `[debug] on_fatal = "debugger"` holds a fatal stop on (the CISC machine's):
/// `console_listen`'s when it names one, else [`POSTMORTEM_LISTEN`]; `None` with `on_fatal =
/// "stop"`.  Refused as [`console`] refuses.
pub fn postmortem(s: &DebugSection) -> Result<Option<SocketAddr>, String> {
    if s.on_fatal != "debugger" {
        return Ok(None);
    }
    Ok(Some(match console(s)? {
        Some(addr) => addr,
        None => parse_endpoint(POSTMORTEM_LISTEN).expect("the postmortem endpoint parses"),
    }))
}

/// The PowerPC AS machine's debugger for `[debug] on_fatal = "debugger"`: the table's own when
/// it names an endpoint; else its endpoints on `127.0.0.1:0` (any free port, named in the
/// session's `gdb.port` and `debug.port`, which `solstice debug DIR` finds), with the table's
/// other keys.  `None` with `on_fatal = "stop"`.
pub fn postmortem_options(s: &DebugSection, base: &Path) -> Result<Option<DebugOptions>, String> {
    if s.on_fatal != "debugger" {
        return Ok(None);
    }
    if let Some(o) = options(s, base)? {
        return Ok(Some(o));
    }
    let any = DebugSection { gdb_listen: "127.0.0.1:0".to_string(), api_listen: "127.0.0.1:0".to_string(), ..s.clone() };
    options(&any, base)
}

/// The banner's line for a `[debug]` table that declares keys but no endpoint: the run has no
/// debugger.  `None` when an endpoint is named or the table declares nothing.
pub fn off_line(c: &crate::config::ChassisConfig) -> Option<&'static str> {
    let declared = c.declared.iter().any(|k| k.starts_with("debug."));
    (declared && c.debug.gdb_listen.is_empty() && c.debug.api_listen.is_empty() && c.debug.console_listen.is_empty())
        .then_some("debugger: off -- [debug] names no endpoint (gdb_listen, api_listen, console_listen)")
}

fn quoted(s: &str) -> String {
    solstice_formats::json::quoted(s)
}

/// A token file the run would read: it must be the owner's alone (mode 0600 or tighter) and
/// hold one line.  A file that is not there yet is made by the run.
fn check_token_file(p: &Path) -> Result<(), String> {
    let Ok(meta) = std::fs::metadata(p) else { return Ok(()) };
    if !meta.is_file() {
        return Err("not a file".to_string());
    }
    if let Some(mode) = solstice_host::fs::open_to_others(&meta) {
        return Err(format!("its mode is {mode:03o}: a token file is its owner's alone (chmod 600)"));
    }
    Ok(())
}

#[cfg(test)]
mod console_tests {
    use super::*;

    fn section(listen: &str, commands: &[&str], allow_remote: bool) -> DebugSection {
        DebugSection { console_listen: listen.into(), console_commands: commands.iter().map(|c| c.to_string()).collect(), allow_remote, ..DebugSection::default() }
    }

    /// `on_fatal = "debugger"` holds a fatal stop on console_listen's endpoint, else on the
    /// default one; `stop` asks for none; console_listen's own rules hold.
    #[test]
    fn the_postmortem_debugger_listens_on_console_listen_or_the_default() {
        let with = |listen: &str, on_fatal: &str| DebugSection { console_listen: listen.into(), on_fatal: on_fatal.into(), ..DebugSection::default() };
        assert_eq!(postmortem(&with("", "stop")), Ok(None));
        assert_eq!(postmortem(&with("127.0.0.1:9300", "stop")), Ok(None), "console_listen alone is not a postmortem");
        assert_eq!(postmortem(&with("", "debugger")), Ok(Some(POSTMORTEM_LISTEN.parse().unwrap())));
        assert_eq!(postmortem(&with("127.0.0.1:9300", "debugger")), Ok(Some("127.0.0.1:9300".parse().unwrap())));
        assert!(postmortem(&with("0.0.0.0:9300", "debugger")).unwrap_err().contains("allow_remote"));
    }

    #[test]
    fn the_cisc_debugger_listens_on_a_loopback_address_unless_remote_is_allowed() {
        assert_eq!(console(&section("", &[], false)), Ok(None));
        assert_eq!(console(&section("127.0.0.1:9240", &["bx *"], false)), Ok(Some("127.0.0.1:9240".parse().unwrap())));
        assert_eq!(console(&section("localhost:9240", &[], false)), Ok(Some("127.0.0.1:9240".parse().unwrap())));
        let remote = console(&section("0.0.0.0:9240", &[], false)).unwrap_err();
        assert!(remote.contains("console_listen") && remote.contains("allow_remote"), "{remote}");
        assert_eq!(console(&section("0.0.0.0:9240", &[], true)), Ok(Some("0.0.0.0:9240".parse().unwrap())));
        assert!(console(&section("9240", &[], false)).unwrap_err().contains("ADDRESS:PORT"));
    }

    #[test]
    fn first_commands_need_the_debugger_to_serve_them() {
        let why = console(&section("", &["b 800000070E46"], false)).unwrap_err();
        assert!(why.contains("console_commands") && why.contains("console_listen"), "{why}");
    }
}
