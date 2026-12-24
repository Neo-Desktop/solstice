//! The machine, operated as its operator operates it: the `solstice` program on a machine
//! directory.  Made with `solstice init`, booted with `solstice boot` (no window), its media
//! changed with `solstice media`, its panel set with `solstice panel`, interrupted with SIGINT,
//! and read through what every run writes: the process's exit status, which names the class the
//! run stopped in, and `events.jsonl` in the run's session (`DIR/sessions/<stamp>/`).

use solstice_host::fs::Duplicate;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpListener};
use std::path::{Path, PathBuf};
use std::process::{Child, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use solstice_devices::stations::{self, StationModel};
use solstice_formats::json;
use solstice_media::medium::{Named, Origin};
use solstice_system::assets;
use solstice_system::config::ChassisConfig;
use solstice_system::media::{self, Location};
use solstice_system::session;
use solstice_system::stops::Class;
use solstice_system::sys;
use solstice_system::work_station;

use crate::pack::{self, Boot, Clock, Pack};

/// The logs a boot writes into its session's directory.
pub const RUN_LOGS: [&str; 3] = ["operator.log", "events.jsonl", "trace.log"];
/// What a kept machine keeps: its declaration, its storage (the DASD images, the service
/// processor's store, its snapshots, and a System/38's disk drives and diskette magazine), and
/// what its printers printed.  Its sessions, its lock and its media cache stay behind.
const KEPT: [&str; 3] = [assets::CHASSIS_FILE, assets::STORAGE, assets::PRINTERS];
/// A System/38's 62PC drives (`storage/62PC1.img` to `storage/62PC6.img`) and its diskette
/// magazine (`storage/diskettes.json` and the copies in `storage/diskettes/`) in its machine
/// directory.
pub const S38_DISKS: &str = "storage";
pub const S38_DISKETTES: &str = "storage/diskettes";

/// How a run ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Exit {
    /// The program's exit status named the class the run stopped in.
    Class(Class),
    /// An exit status no class has: the program refused or failed before the run.
    Status(i32),
    /// Killed by a signal.
    Signal(i32),
}

impl Exit {
    fn of(status: ExitStatus) -> Exit {
        match (status.code(), solstice_host::process::exit_signal(&status)) {
            (Some(code), _) => {
                let classes = [Class::Cap, Class::Operator, Class::Guest, Class::Emulator, Class::Hang, Class::Unclassified];
                classes.into_iter().find(|c| c.exit_status() == code).map_or(Exit::Status(code), Exit::Class)
            }
            (None, Some(sig)) => Exit::Signal(sig),
            (None, None) => Exit::Status(-1),
        }
    }
}

impl std::fmt::Display for Exit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Exit::Class(c) => write!(f, "{} (exit {})", c.name(), c.exit_status()),
            Exit::Status(s) => write!(f, "exit {s}"),
            Exit::Signal(s) => write!(f, "signal {s}"),
        }
    }
}

/// One record of `events.jsonl`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Event {
    pub step: u64,
    pub kind: String,
    pub text: String,
}

impl Event {
    /// The SRC an SRC event posts: its first word of eight hexadecimal digits.
    pub fn src(&self) -> Option<&str> {
        if !self.kind.starts_with("SRC") {
            return None;
        }
        self.text.split_whitespace().find(|w| w.len() == 8 && w.chars().all(|c| c.is_ascii_hexdigit()))
    }

    /// The control panel's power-on was refused (a `RUN` event): the machine stays in standby.
    pub fn refused_power_on(&self) -> bool {
        self.kind == "RUN" && self.text.starts_with("The power-on was refused")
    }

    /// The console did not take a key its client sent (a `CONSOLE` event): the key's AID and
    /// the fields sent with it.  The client typed it on a display the system had taken down.
    pub fn key_not_taken(&self) -> Option<(u8, usize)> {
        let rest = self.text.strip_prefix("Key not taken: AID ").filter(|_| self.kind == "CONSOLE")?;
        let (aid, rest) = rest.split_once(", ")?;
        Some((u8::from_str_radix(aid, 16).ok()?, rest.split_once(' ')?.0.parse().ok()?))
    }

    /// The machine's processor lost its power and the run stands by (a `RUN` event).
    pub fn standby(&self) -> bool {
        self.kind == "RUN" && self.text.starts_with("Standby:")
    }

    /// The IPL a `RUN` event begins: `IPL N: ...`.
    pub fn ipl(&self) -> Option<u32> {
        if self.kind != "RUN" {
            return None;
        }
        self.text.strip_prefix("IPL ")?.split_once(':')?.0.parse().ok()
    }
}

/// A machine directory, the program that runs it, and its console as the declaration says.
pub struct Machine {
    bin: PathBuf,
    dir: PathBuf,
    console: Reach,
    /// The displays on an own-code twinax controller's cable: (C.P.A, their terminal).
    glasses: Vec<(String, SocketAddr)>,
    /// The keymap each twinax controller's terminals read keys by (`mac`, `pc`, or a file), by
    /// the controller's card position.
    keymaps: Vec<(String, String)>,
}

/// How an operator reaches a display.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reach {
    /// A TN5250 listener, and the display station the operator announces.
    Tn5250(SocketAddr, &'static StationModel),
    /// The plain terminal of a display on a twinax controller that runs its own code.
    Glass(SocketAddr),
}

impl Reach {
    pub fn addr(&self) -> SocketAddr {
        match self {
            Reach::Tn5250(a, _) | Reach::Glass(a) => *a,
        }
    }
}

impl Machine {
    /// Make a machine in `dir` (which must not exist): `solstice init` with `flags`, then the
    /// clock.  The console is the one `flags` declare (`--station 0.0=TYPE-MODEL:PORT`); where
    /// they declare none, the console `init` declares, on a free port.  The display stations
    /// `init` declares on a System/38 (30-00 to 30-03) are moved to free ports the same way, each
    /// unless `flags` name it or take its controller out: two runs never contend for one listener.
    pub fn init(bin: &Path, dir: &Path, flags: &[String], clock: &Clock, keys: &[(String, String, String)]) -> Result<Machine, String> {
        let mut args: Vec<String> = vec!["init".into(), dir.display().to_string()];
        args.extend(flags.iter().cloned());
        if !declares_console(flags) {
            args.push("--station".into());
            args.push(format!("0.0={}:{}", stations::CONSOLE.name(), free_port()?));
        }
        for w in work_station::WorkStation::s38_defaults() {
            if keeps_default_work_station(flags, &w.name()) {
                args.push("--station".into());
                args.push(format!("{}={}:{}", w.name(), w.device(), free_port()?));
            }
        }
        let fail = |e: String| format!("`solstice init` failed: {e}");
        solstice_host::process::program(bin)
            .args(&args)
            .stdin(Stdio::null())
            .output()
            .map_err(|e| fail(format!("{}: {e}", bin.display())))
            .and_then(|out| {
                if out.status.success() {
                    Ok(())
                } else {
                    Err(fail(format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr)).trim().to_string()))
                }
            })?;
        set_clock(dir, clock)?;
        set_keys(dir, keys)?;
        Machine::adopt(bin, dir)
    }

    /// Take over a machine directory: one `init` made, or a kept disk copied in.
    pub fn adopt(bin: &Path, dir: &Path) -> Result<Machine, String> {
        let declared = assets::load_chassis(&dir.display().to_string()).map_err(|e| e.0)?;
        let console = console_of(&declared)?;
        let ip = listen_ip(&declared);
        let glasses = declared.twinax_stations.iter().filter(|s| s.display().is_some()).map(|s| (s.name(), SocketAddr::new(ip, s.listen_port))).collect();
        let keymaps = declared
            .twinax_controllers
            .iter()
            .map(|c| {
                let keymap = match &c.keymap {
                    solstice_system::twinax_controller::Keymap::File(f) => dir.join(f).display().to_string(),
                    k => k.name().to_string(),
                };
                (c.position.to_string(), keymap)
            })
            .collect();
        Ok(Machine { bin: bin.to_path_buf(), dir: dir.to_path_buf(), console, glasses, keymaps })
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// How the operator reaches the console.
    pub fn console(&self) -> &Reach {
        &self.console
    }

    /// The terminal of the twinax display `name` (C.P.A), declared with a port.
    pub fn glass(&self, name: &str) -> Result<SocketAddr, String> {
        self.glasses.iter().find(|(n, _)| n == name).map(|(_, a)| *a).ok_or_else(|| format!("the machine declares no twinax display {name} with a terminal ([twinax_station.\"{name}\"] port)"))
    }

    /// The keymap the terminal of the twinax display `name` (C.P.A) reads keys by: its
    /// controller's.  `None` is the console, on the first controller.
    pub fn keymap(&self, name: Option<&str>) -> &str {
        let position = name.and_then(|n| n.split('.').next());
        let of = self.keymaps.iter().find(|(p, _)| Some(p.as_str()) == position).or_else(|| self.keymaps.first().filter(|_| position.is_none()));
        of.map_or("mac", |(_, k)| k.as_str())
    }

    /// Boot the machine (`disc` in the optical drive, or the tape unit when it is a tape image:
    /// [`is_tape`]); the program's terminal output goes to `out`.
    pub fn boot(&self, boot: &Boot, disc: Option<&str>, out: &Path) -> Result<Run, String> {
        let mut args = vec!["boot".to_string(), "--ipl".into(), boot.ipl.letter().into()];
        if let Some(k) = boot.keylock {
            args.extend(["--keyswitch".to_string(), k.letter().into()]);
        }
        self.start(args, disc, out)
    }

    /// `solstice plugin`: power applied, no IPL; the machine stands by for the panel.
    pub fn plugin(&self, disc: Option<&str>, out: &Path) -> Result<Run, String> {
        self.start(vec!["plugin".to_string()], disc, out)
    }

    /// Start the program on this machine with `verb`'s arguments, the machine named after the
    /// command, the console's window closed, its output in `out`.
    fn start(&self, verb: Vec<String>, disc: Option<&str>, out: &Path) -> Result<Run, String> {
        // the run's events are its own session's: not the one `current` names before it starts
        let events = events_tail(&self.dir);
        let mut args = verb;
        args.insert(1, self.dir.display().to_string());
        args.push("--no-panel".into());
        if let Some(d) = disc {
            args.push(if is_tape(d) { "--tape" } else { "--cdrom" }.into());
            args.push(d.to_string());
        }
        let log = File::create(out).map_err(|e| format!("{}: {e}", out.display()))?;
        let err = log.duplicate().map_err(|e| e.to_string())?;
        let child = solstice_host::display::hide(&mut solstice_host::process::program(&self.bin))
            .args(&args)
            .stdin(Stdio::null())
            .stdout(log)
            .stderr(err)
            .spawn()
            .map_err(|e| format!("{}: {e}", self.bin.display()))?;
        Ok(Run { child, events, exit: None })
    }

    /// `solstice media load LOCATION` (a path or a URL): the program fetches what it must and
    /// puts the request to the running machine.
    pub fn media_load(&self, location: &str) -> Result<String, String> {
        let mut args = vec!["media".to_string(), self.dir.display().to_string()];
        if is_tape(location) {
            args.push("--tape".into());
        }
        args.extend(["load".to_string(), location.to_string()]);
        self.command(&args)
    }

    /// `solstice media DIR --diskette load PLACE PATH`, or with no path `eject PLACE`.
    pub fn media_diskette(&self, place: &str, path: Option<&str>) -> Result<String, String> {
        let mut args = vec!["media".to_string(), self.dir.display().to_string(), "--diskette".into()];
        match path {
            Some(p) => args.extend(["load".to_string(), place.to_string(), p.to_string()]),
            None => args.extend(["eject".to_string(), place.to_string()]),
        }
        self.command(&args)
    }

    pub fn media_eject(&self) -> Result<String, String> {
        self.command(&["media".into(), self.dir.display().to_string(), "eject".into()])
    }

    pub fn panel(&self, words: &[String]) -> Result<String, String> {
        let mut args = vec!["panel".to_string(), self.dir.display().to_string()];
        args.extend(words.iter().cloned());
        self.command(&args)
    }

    /// Run the program to its end; its output, or why it failed with that output.
    fn command(&self, args: &[String]) -> Result<String, String> {
        let out = solstice_host::display::hide(&mut solstice_host::process::program(&self.bin))
            .args(args)
            .stdin(Stdio::null())
            .output()
            .map_err(|e| format!("{}: {e}", self.bin.display()))?;
        let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        if out.status.success() {
            Ok(text)
        } else {
            Err(format!("`solstice {}` failed ({}): {}", args.first().map_or("", String::as_str), out.status, text.trim()))
        }
    }

    /// Copy the machine -- its declaration, its storage (the disks sparse, the service processor's
    /// store) and its printers' jobs -- into `to`, leaving its sessions and the media cache behind.
    pub fn keep(&self, to: &Path) -> Result<(), String> {
        copy_machine(&self.dir, to)
    }

    /// A System/38's 62PC drives, `n` of them (1-6), new: an empty file for each (the boot makes
    /// it whole), and none for drives past `n` (`init` makes drives 1 and 2); with `dfc` a new
    /// 9332 model 400, 9335 model B01 or 3370 model 1 or 2 too, `units` of them (1-16; a 3370's
    /// 1-8), their actuators' files from OU C0 on through string 2 (C0-CF) and then strings 3 and
    /// 4 (E0-EF) (`storage/9332-C0.img`, `9332-C1.img`, ... or `9335-C0.img`, ..., or
    /// `3370-C0.img`, ..., or `3370-2-C0.img`, ...), and none past them, none of the other
    /// kinds', and none without it.
    pub fn new_drives(&self, n: u8, dfc: Option<&str>, units: u8) -> Result<(), String> {
        let disks = self.dir.join(S38_DISKS);
        fs::create_dir_all(&disks).map_err(|e| format!("{}: {e}", disks.display()))?;
        let pcs = (1..=6u8).map(|k| (n >= k, format!("62PC{k}.img")));
        // the actuators' OUs, strings 1-4: as solstice_machine_impi::s38_9332::Dfc::ACTUATORS, written
        // out because solstice-qa does not depend on that crate
        let ous: Vec<u8> = (0xC0..=0xCFu8).chain(0xE0..=0xEF).collect();
        let dfcs = ["9332", "9335", "3370", "3370-2"].into_iter().flat_map(move |d| ous.clone().into_iter().enumerate().map(move |(k, ou)| (dfc == Some(d) && k < 2 * usize::from(units), format!("{d}-{ou:02X}.img"))));
        for (wanted, name) in pcs.chain(dfcs) {
            let p = disks.join(name);
            if wanted {
                File::create(&p).map_err(|e| format!("{}: {e}", p.display()))?;
            } else if p.exists() {
                fs::remove_file(&p).map_err(|e| format!("{}: {e}", p.display()))?;
            }
        }
        Ok(())
    }

    /// The diskettes `from` names copied into the machine for `location`, by `solstice media
    /// --diskette load`'s own rules ([`media::diskette_load`]: a magazine takes a directory of
    /// `.imd` files, or one file for its slot 1), each where that command takes them back: a
    /// magazine's in `storage/diskettes/M1/` (or `M2/`), each named for its slot (`03-SLV1C.imd`),
    /// an I/O slot's in `storage/diskettes/S1/` (`S2/`, `S3/`).  The copies are writable: the
    /// system writes to them, so the pack's media stay as they are.  The copies made before for
    /// the location's places are removed first.  What it returns: each position and its copy,
    /// relative to the machine directory.  A kept machine's magazine so loads again as it is:
    /// `solstice media DIR --diskette load M1 KEPT/storage/diskettes/M1`.
    pub fn place_copies(&self, location: Location, from: &Path) -> Result<Vec<(u8, PathBuf)>, String> {
        let media::MediaRequest::Diskettes { files, .. } = media::diskette_load(location, &from.display().to_string())? else {
            return Err(format!("{}: not a diskette load", from.display()));
        };
        self.clear_copies(location)?;
        let mut put = Vec::new();
        for (position, src) in files {
            let (folder, slot) = copy_folder(position);
            let name = src.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
            // named `.imd` whatever the source's case: `solstice media` takes a folder's `.imd`
            // files only, and a magazine is handed over as its folder
            let name = match slot {
                Some(n) => format!("{n:02}-{}", imd_name(unnumbered(&name))),
                None => imd_name(unnumbered(&name)),
            };
            let rel = Path::new(S38_DISKETTES).join(folder).join(name);
            let to = self.dir.join(&rel);
            fs::create_dir_all(to.parent().unwrap_or(&self.dir)).map_err(|e| format!("{}: {e}", self.dir.display()))?;
            fs::copy(&src, &to).map_err(|e| format!("{} -> {}: {e}", src.display(), to.display()))?;
            let mut perm = fs::metadata(&to).map_err(|e| format!("{}: {e}", to.display()))?.permissions();
            if perm.readonly() {
                #[allow(clippy::permissions_set_readonly_false)]
                perm.set_readonly(false);
                fs::set_permissions(&to, perm).map_err(|e| format!("{}: {e}", to.display()))?;
            }
            put.push((position, rel));
        }
        Ok(put)
    }

    /// The copies [`Machine::place_copies`] made for `location`'s places removed, and those an
    /// earlier runner left for any of them in `storage/diskettes/` itself, each named for its
    /// place (`M1.3-SLV1C.imd`, or a magazine's folder `M1-DIR/`): a kept machine's copies of
    /// the diskettes it no longer holds would be copied into every later keep.
    pub fn clear_copies(&self, location: Location) -> Result<(), String> {
        let base = self.dir.join(S38_DISKETTES);
        for position in location.positions() {
            let (folder, slot) = copy_folder(position);
            let Ok(entries) = fs::read_dir(base.join(folder)) else { continue };
            for e in entries.flatten() {
                let name = e.file_name().to_string_lossy().to_string();
                if is_imd(&name) && (slot.is_none() || slot_of(&name) == slot) {
                    fs::remove_file(e.path()).map_err(|err| format!("{}: {err}", e.path().display()))?;
                }
            }
        }
        let held: Vec<u8> = location.positions().collect();
        let Ok(entries) = fs::read_dir(&base) else { return Ok(()) };
        for e in entries.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            let Some(old) = name.split_once('-').and_then(|(place, _)| place.parse::<Location>().ok()) else { continue };
            if !old.positions().any(|p| held.contains(&p)) {
                continue;
            }
            let path = e.path();
            let gone = if path.is_dir() { fs::remove_dir_all(&path) } else { fs::remove_file(&path) };
            gone.map_err(|err| format!("{}: {err}", path.display()))?;
        }
        Ok(())
    }

    /// What `solstice media --diskette load` is given for `location` once [`Machine::place_copies`]
    /// has made its copies: a magazine's folder, or the one copy.
    pub fn own_copy(&self, location: Location, from: &Path) -> Result<PathBuf, String> {
        let put = self.place_copies(location, from)?;
        match put.first() {
            Some((_, one)) if !location.magazine() => Ok(self.dir.join(one)),
            _ => Ok(self.dir.join(S38_DISKETTES).join(location.to_string())),
        }
    }

    /// The drive before the boot: `location` emptied, or (with `from`) holding copies of the
    /// diskettes `from` names ([`Machine::place_copies`]), in `storage/diskettes.json`
    /// (`solstice_media::s38_diskette`).  `None` for `location` empties every place.
    pub fn magazine(&self, location: Option<Location>, from: Option<&Path>) -> Result<(), String> {
        use solstice_media::s38_diskette;
        let storage = self.dir.join("storage");
        let Some(location) = location else {
            for l in Location::ALL {
                self.clear_copies(l)?;
            }
            return s38_diskette::save(&storage, &[]);
        };
        let put = match from {
            Some(from) => self.place_copies(location, from)?,
            None => {
                self.clear_copies(location)?;
                Vec::new()
            }
        };
        s38_diskette::change(&storage, location.positions(), &put).map(|_| ())
    }
}

/// The folder of `storage/diskettes/` a diskette in `position` (1-23) is copied into, and the
/// slot its name begins with (none in an I/O slot's): `M1` and 1-10, `M2` and 1-10, `S1`-`S3`.
fn copy_folder(position: u8) -> (String, Option<u8>) {
    match position {
        1..=10 => ("M1".to_string(), Some(position)),
        11..=20 => ("M2".to_string(), Some(position - 10)),
        p => (format!("S{}", p.saturating_sub(20)), None),
    }
}

/// The slot a diskette file's name begins with (`03-SLV1C.imd`), as `solstice media` reads it.
fn slot_of(name: &str) -> Option<u8> {
    name.split_once('-').and_then(|(n, _)| n.parse::<u8>().ok())
}

/// Whether a file's name is a diskette's: it ends `.imd`, in any case.
fn is_imd(name: &str) -> bool {
    name.len() > 4 && name.is_char_boundary(name.len() - 4) && name[name.len() - 4..].eq_ignore_ascii_case(".imd")
}

/// A diskette's name for its copy: ending `.imd` in lower case (`AIPL.IMD` is `AIPL.imd`, a
/// name with no `.imd` is given one).
fn imd_name(name: &str) -> String {
    if is_imd(name) {
        format!("{}.imd", &name[..name.len() - 4])
    } else {
        format!("{name}.imd")
    }
}

/// A diskette file's name without the slot it begins with.
fn unnumbered(name: &str) -> &str {
    match name.split_once('-') {
        Some((n, rest)) if n.parse::<u8>().is_ok() => rest,
        _ => name,
    }
}

/// The clock section of the declaration: `instructions` replaces whatever `init` wrote with the
/// instruction-counting clock, its starting time of day and its rate if the pack names one;
/// `wall` keeps `init`'s.
fn set_clock(dir: &Path, clock: &Clock) -> Result<(), String> {
    let Clock::Instructions { tod_start, rate } = clock else { return Ok(()) };
    let path = dir.join("chassis.toml");
    let text = fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut section = format!("[clock]\nsource = \"instructions\"\ntod_start = {}\n", json::quoted(tod_start));
    if let Some(r) = rate {
        section.push_str(&format!("rate = {r}\n"));
    }
    fs::write(&path, with_section(&text, "clock", &section)).map_err(|e| format!("{}: {e}", path.display()))
}

/// The pack's clock on a disk a phase starts from, in the machine's `chassis.toml` in `dir`:
/// `instructions` set on it as on a fresh machine; `wall` leaves the disk's own clock as it is
/// (a pack with no clock line says `wall` too).  What it did, in words for the phase's log, or
/// `None` when there is nothing to say: a `wall` pack on a disk that runs on the host's clock.
pub fn set_clock_on_disk(dir: &Path, clock: &Clock) -> Result<Option<String>, String> {
    match clock {
        Clock::Instructions { tod_start, .. } => {
            set_clock(dir, clock)?;
            Ok(Some(format!("the pack's instruction clock, from {tod_start}, set on the disk's declaration")))
        }
        Clock::Wall => {
            // only `[clock] source` is read: a log line is no reason to refuse the phase
            let path = dir.join("chassis.toml");
            let text = fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
            let source = solstice_formats::toml::parse(&text).ok().and_then(|t| {
                let clock = t.get("clock")?.as_table()?;
                clock.get("source")?.as_str().map(str::to_string)
            });
            Ok((source.as_deref() == Some(solstice_system::config::ClockSource::Instructions.name()))
                .then(|| "the disk keeps the instruction clock its declaration names: the pack's `clock wall` leaves a disk's clock as it is".to_string()))
        }
    }
}

/// The pack's declaration keys (`chassis TABLE KEY = VALUE`) set in the machine's
/// `chassis.toml` in `dir`: on a machine `init` made, and on a disk a phase starts from.
pub fn set_keys(dir: &Path, keys: &[(String, String, String)]) -> Result<(), String> {
    if keys.is_empty() {
        return Ok(());
    }
    let path = dir.join("chassis.toml");
    let mut text = fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    for (table, key, value) in keys {
        text = with_key(&text, table, key, value);
    }
    fs::write(&path, text).map_err(|e| format!("{}: {e}", path.display()))
}

/// `text` (a TOML declaration) with `key = value` in the table `[table]`: the key's line
/// replaced where the table has it, added at the table's head where not, the table added at the
/// end where there is none.
fn with_key(text: &str, table: &str, key: &str, value: &str) -> String {
    let header = format!("[{table}]");
    let line = format!("{key} = {value}");
    let mut out: Vec<String> = Vec::new();
    let (mut inside, mut found, mut done) = (false, false, false);
    for l in text.lines() {
        let t = l.split('#').next().unwrap_or("").trim();
        if t.starts_with('[') {
            inside = t == header;
            if inside {
                found = true;
                out.push(l.to_string());
                continue;
            }
        }
        if inside && !done && t.split('=').next().map(str::trim) == Some(key) && t.contains('=') {
            out.push(line.clone());
            done = true;
            continue;
        }
        out.push(l.to_string());
    }
    if found && !done {
        let at = out.iter().position(|l| l.split('#').next().unwrap_or("").trim() == header).expect("found") + 1;
        out.insert(at, line);
    } else if !found {
        out.push(String::new());
        out.push(header);
        out.push(line);
    }
    let mut s = out.join("\n");
    s.push('\n');
    s
}

/// Whether `init` flags declare the console, station 0.0.
/// Whether `flags` make a System/38 (`--model S38`) and leave the display station `init` declares
/// at `name` (30-00) alone: they neither name it (`--station 30-00=...`, `--remove-station
/// 30-00`) nor take its controller out.
fn keeps_default_work_station(flags: &[String], name: &str) -> bool {
    let value = |name: &'static str| flags.windows(2).filter(move |w| w[0] == name).map(|w| w[1].trim().to_string());
    let s38 = value("--model").any(|m| m == solstice_system::config::S38_MODEL);
    let named = value("--station").chain(value("--remove-station")).any(|v| v.split('=').next() == Some(name));
    let taken_out = value("--remove-work-station-controller").next().is_some();
    s38 && !named && !taken_out
}

fn declares_console(flags: &[String]) -> bool {
    // the built-in function's console, or an own-code twinax controller's in its place
    let console = |v: &str| v.starts_with("0.0=") || v.starts_with("2.0.0=");
    flags.windows(2).any(|w| w[0] == "--station" && console(&w[1])) || flags.iter().any(|f| f.strip_prefix("--station=").is_some_and(console))
}

/// The address the machine's listeners are reached at: the first `[listen]` address, the host's
/// own loopback address where that is every interface's.
fn listen_ip(declared: &ChassisConfig) -> IpAddr {
    match declared.listen.addresses.first() {
        Some(IpAddr::V4(ip)) if ip.is_unspecified() => IpAddr::V4(Ipv4Addr::LOCALHOST),
        Some(IpAddr::V6(ip)) if ip.is_unspecified() => IpAddr::V6(Ipv6Addr::LOCALHOST),
        Some(ip) => *ip,
        None => IpAddr::V4(Ipv4Addr::LOCALHOST),
    }
}

/// The console a declaration names: the plain terminal of display 2.0.0 when a twinax controller
/// that runs its own code is in the built-in function's place, else the TN5250 listener of
/// `[station."0.0"]` and its display station.
fn console_of(declared: &ChassisConfig) -> Result<Reach, String> {
    let ip = listen_ip(declared);
    if declared.twinax_controllers.iter().any(|c| c.replaces_built_in()) {
        if let Some(t) = declared.twinax_stations.iter().find(|s| s.console() && s.display().is_some()) {
            return Ok(Reach::Glass(SocketAddr::new(ip, t.listen_port)));
        }
    }
    let console = declared.stations.iter().find(|s| s.console() && !s.printer()).ok_or("the declaration has no console ([station.\"0.0\"], or a twinax display 2.0.0 on a controller in card position 2)")?;
    let port = console.listen_port.ok_or("the declaration's console has no port ([station.\"0.0\"] port)")?;
    let station = stations::lookup(&console.ccin, &console.model)
        .ok_or_else(|| format!("the console is a {}, which is no station of the catalog", console.device()))?;
    Ok(Reach::Tn5250(SocketAddr::new(ip, port), station))
}

/// Fetch the media named by URL that the phases `wanted` use into `results`' cache
/// (`RESULTS/cache/media`, where every machine there finds them), before any run wants them:
/// the names fetched.  An error names the medium, never its URL.
pub fn prefetch(pack: &Pack, root: Option<&str>, wanted: &[u32], results: &Path) -> Result<Vec<String>, String> {
    let cache = results.join("cache").join("media");
    let mut fetched = Vec::new();
    for name in pack.media_used(wanted) {
        // a medium in the machine, and one the runner builds, has no location to fetch from
        let Some(medium) = pack.medium(name).filter(|m| !m.location.is_empty()) else { continue };
        let Ok(loc) = pack::locate(root, &medium.location) else { continue };
        let named @ Named::Url(_) = Named::given(&loc) else { continue };
        let med = solstice_media::medium::resolve(Some(&named), Origin::Pack, Some(&cache));
        if med.path.is_none() {
            return Err(format!("the medium {name} could not be fetched: {}", med.why.replace(&loc, &format!("<{name}>"))));
        }
        fetched.push(name.to_string());
    }
    Ok(fetched)
}

/// Copy a machine directory's state ([`KEPT`]) from `from` into `to` (made fresh).
pub fn copy_machine(from: &Path, to: &Path) -> Result<(), String> {
    if to.exists() {
        solstice_host::fs::remove_tree(to).map_err(|e| format!("{}: {e}", to.display()))?;
    }
    fs::create_dir_all(to).map_err(|e| format!("{}: {e}", to.display()))?;
    for name in KEPT {
        let path = from.join(name);
        if path.is_dir() {
            copy_tree(&path, &to.join(name))?;
        } else if path.is_file() {
            copy_sparse(&path, &to.join(name))?;
        }
    }
    Ok(())
}

/// The files under `from` into `to`, made, each as [`copy_sparse`] copies it; a DASD image's
/// lock file stays behind.
fn copy_tree(from: &Path, to: &Path) -> Result<(), String> {
    fs::create_dir_all(to).map_err(|e| format!("{}: {e}", to.display()))?;
    for entry in fs::read_dir(from).map_err(|e| format!("{}: {e}", from.display()))? {
        let entry = entry.map_err(|e| e.to_string())?;
        let name = entry.file_name();
        let kind = entry.file_type().map_err(|e| e.to_string())?;
        if kind.is_dir() {
            copy_tree(&entry.path(), &to.join(&name))?;
        } else if kind.is_file() && !name.to_string_lossy().ends_with(".lock") {
            copy_sparse(&entry.path(), &to.join(&name))?;
        }
    }
    Ok(())
}

/// A copy that keeps a disk image's holes.
fn copy_sparse(from: &Path, to: &Path) -> Result<(), String> {
    solstice_system::sys::copy_sparse(from, to).map_err(|e| format!("{} -> {}: {e}", from.display(), to.display()))
}

/// A port nothing listens on now.
fn free_port() -> Result<u16, String> {
    let l = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).map_err(|e| format!("no free port: {e}"))?;
    l.local_addr().map(|a| a.port()).map_err(|e| e.to_string())
}

/// `text` (a TOML declaration) with the table `[name]` replaced by `section`, or `section`
/// added at the end where there is none.
fn with_section(text: &str, name: &str, section: &str) -> String {
    let header = format!("[{name}]");
    let mut out = String::new();
    let mut skipping = false;
    let mut replaced = false;
    for line in text.lines() {
        let t = line.trim_start();
        if t.starts_with('[') {
            skipping = t.split('#').next().map(str::trim) == Some(header.as_str());
            if skipping {
                out.push_str(section);
                replaced = true;
                continue;
            }
        }
        if !skipping {
            out.push_str(line);
            out.push('\n');
        }
    }
    if !replaced {
        out.push('\n');
        out.push_str(section);
    }
    out
}

/// A running boot.
pub struct Run {
    child: Child,
    events: Tail,
    exit: Option<Exit>,
}

impl Run {
    /// How the run ended, once it has.
    pub fn exited(&mut self) -> Option<Exit> {
        if self.exit.is_none() {
            if let Ok(Some(status)) = self.child.try_wait() {
                self.exit = Some(Exit::of(status));
            }
        }
        self.exit
    }

    /// SIGINT: the operator's stop.
    pub fn interrupt(&mut self) -> Result<(), String> {
        if self.exited().is_some() {
            return Ok(());
        }
        sys::interrupt(self.child.id() as i32).map_err(|e| format!("SIGINT: {e}"))
    }

    /// Stop the run the way the operator does, SIGINT, and give it `grace` to end before it
    /// is killed.
    pub fn stop(&mut self, grace: Duration) {
        if self.exited().is_some() {
            return;
        }
        let _ = self.interrupt();
        let until = Instant::now() + grace;
        while self.exited().is_none() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(200));
        }
        if self.exited().is_none() {
            self.kill();
        }
    }

    /// The end of a run that would not stop.
    pub fn kill(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        self.exited();
    }

    /// The events written since the last call.
    pub fn events(&mut self) -> Vec<Event> {
        self.events.read()
    }

    /// What stopped the run, once it has ended: the text of the STOP record its session wrote
    /// last into `events.jsonl` (`MACHINE CHECK: ...`, `GUEST POWERED OFF THE MACHINE ...`),
    /// read apart from [`Run::events`].  `None` while it runs, or when the run wrote no such
    /// record (it never opened its session, or it was killed).
    pub fn stop_text(&mut self) -> Option<String> {
        self.exited()?;
        self.events.stop_text()
    }
}

impl Drop for Run {
    fn drop(&mut self) {
        if self.exited().is_none() {
            self.kill();
        }
    }
}

/// `events.jsonl` of the session a run opens, read as it grows: the session is the one
/// `sessions/current` names once it names another than the one before the run began.
struct Tail {
    machine: PathBuf,
    before: Option<PathBuf>,
    path: Option<PathBuf>,
    offset: u64,
    partial: Vec<u8>,
}

/// The events of the next session of the machine in `machine`.
fn events_tail(machine: &Path) -> Tail {
    Tail { machine: machine.to_path_buf(), before: session::current(machine), path: None, offset: 0, partial: Vec::new() }
}

impl Tail {
    fn read(&mut self) -> Vec<Event> {
        if self.path.is_none() {
            match session::current(&self.machine) {
                Some(s) if Some(&s) != self.before.as_ref() => self.path = Some(s.join("events.jsonl")),
                _ => return Vec::new(),
            }
        }
        let Some(path) = &self.path else { return Vec::new() };
        let Ok(mut f) = File::open(path) else { return Vec::new() };
        if f.seek(SeekFrom::Start(self.offset)).is_err() {
            return Vec::new();
        }
        let mut more = Vec::new();
        if f.read_to_end(&mut more).is_err() {
            return Vec::new();
        }
        self.offset += more.len() as u64;
        self.partial.extend_from_slice(&more);
        let mut out = Vec::new();
        while let Some(nl) = self.partial.iter().position(|&b| b == b'\n') {
            let line: Vec<u8> = self.partial.drain(..=nl).collect();
            if let Some(e) = parse_event(&String::from_utf8_lossy(&line)) {
                out.push(e);
            }
        }
        out
    }
}

impl Tail {
    /// The session's `events.jsonl`, once the run has opened its session.
    fn session_events(&self) -> Option<PathBuf> {
        self.path.clone().or_else(|| session::current(&self.machine).filter(|s| Some(s) != self.before.as_ref()).map(|s| s.join("events.jsonl")))
    }

    /// The text of the last STOP record in the session's events.
    fn stop_text(&self) -> Option<String> {
        let text = fs::read_to_string(self.session_events()?).ok()?;
        text.lines().rev().find_map(stop_record)
    }
}

/// The stop's text, when `line` is a STOP record of `events.jsonl`.
fn stop_record(line: &str) -> Option<String> {
    let v = json::parse(line.trim()).ok()?;
    (v.get("kind")?.as_str()? == "STOP").then(|| v.get("text").and_then(json::Value::as_str).unwrap_or("").to_string())
}

fn parse_event(line: &str) -> Option<Event> {
    let v = json::parse(line.trim()).ok()?;
    Some(Event {
        step: v.get("step").and_then(json::Value::as_i64).unwrap_or(0).max(0) as u64,
        kind: v.get("kind")?.as_str()?.to_string(),
        text: v.get("text").and_then(json::Value::as_str).unwrap_or("").to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A medium with no location of its own (in the machine, or built by the runner) is not
    /// looked for at the media root.
    #[test]
    fn a_medium_without_a_location_is_not_fetched() {
        let pack = pack::parse("release X\nmedia m = in machine \"storage/x.tap\"\nmedia t = built blank tap\nphase 1\n boot D M\n step \"a\"\n  media load m; media load t\n end stop OPERATOR").unwrap();
        assert_eq!(pack.media_used(&[1]), ["m", "t"]);
        let results = std::env::temp_dir().join(format!("solstice-qa-prefetch-{}", std::process::id()));
        // a root nothing answers at: a fetch would be an error
        assert_eq!(prefetch(&pack, Some("http://127.0.0.1:1/media"), &[1], &results).unwrap(), Vec::<String>::new());
        let _ = fs::remove_dir_all(&results);
    }

    #[test]
    fn the_clock_section_is_replaced_or_added() {
        let with = "[machine]\nmodel = \"\"\n\n[clock]                # c\nsource = \"host\"\nrate = 5\n\n[optical]\ntype = \"x\"\n";
        let s = "[clock]\nsource = \"instructions\"\n";
        assert_eq!(with_section(with, "clock", s), "[machine]\nmodel = \"\"\n\n[clock]\nsource = \"instructions\"\n[optical]\ntype = \"x\"\n");
        assert_eq!(with_section("[machine]\n", "clock", s), "[machine]\n\n[clock]\nsource = \"instructions\"\n");
    }

    #[test]
    fn the_console_is_station_0_0_of_the_declaration() {
        use solstice_system::config::{self, Listen};
        let mut c = config::default_chassis();
        let flag = |text: &str| assets::station_flag(text).unwrap();
        c.stations = vec![flag("1.0=3477-FC:9502"), flag("0.0=3179-2:9501")];
        let every = |ip: &str| Listen { addresses: vec![ip.parse().unwrap()], control_port: 0 };
        for (listen, want) in [(every("0.0.0.0"), "127.0.0.1:9501"), (every("::"), "[::1]:9501"), (every("192.168.1.20"), "192.168.1.20:9501")] {
            c.listen = listen;
            let Reach::Tn5250(addr, station) = console_of(&c).unwrap() else { panic!("a TN5250 console") };
            assert_eq!((addr.to_string(), station.name()), (want.to_string(), "3179-2".to_string()));
        }
        c.stations.retain(|s| !s.console());
        assert!(console_of(&c).unwrap_err().contains("no console"));
    }

    #[test]
    fn a_declaration_key_is_replaced_added_or_given_its_table() {
        let t = "[log]                # the logs\nlevel = \"quiet\"\n\n[clock]\nsource = \"host\"\n";
        assert_eq!(with_key(t, "log", "level", "\"verbose\""), "[log]                # the logs\nlevel = \"verbose\"\n\n[clock]\nsource = \"host\"\n");
        assert_eq!(with_key(t, "log", "keep_state_at_stop", "true"), "[log]                # the logs\nkeep_state_at_stop = true\nlevel = \"quiet\"\n\n[clock]\nsource = \"host\"\n");
        assert_eq!(with_key("[machine]\n", "log", "keep_state_at_stop", "true"), "[machine]\n\n[log]\nkeep_state_at_stop = true\n");
    }

    #[test]
    fn an_ipl_event_names_its_number() {
        let e = |kind: &str, text: &str| Event { step: 0, kind: kind.into(), text: text.into() };
        assert_eq!(e("RUN", "IPL 2: type A, keylock manual -- the system's request").ipl(), Some(2));
        assert_eq!(e("RUN", "IPL type D: the load source is the OPTICAL drive").ipl(), None);
        assert_eq!(e("CONSOLE", "IPL 2: x").ipl(), None);
        assert_eq!(e("CONSOLE", "Key not taken: AID F1, 2 field(s): the console's keyboard is locked").key_not_taken(), Some((0xF1, 2)));
        assert_eq!(e("CONSOLE", "Panel: Key not taken").key_not_taken(), None);
        assert_eq!(e("RUN", "Key not taken: AID F1, 2 field(s): x").key_not_taken(), None);
    }

    #[test]
    fn a_console_in_the_flags_is_the_packs() {
        let f = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert!(declares_console(&f(&["--serial", "1", "--station", "0.0=3179-2:9501"])));
        assert!(declares_console(&f(&["--station=0.0=3179-2:9501"])));
        assert!(!declares_console(&f(&["--station", "1.0=3179-2:9502", "--printer", "3.0"])));
        // a System/38's default display stations are moved to free ports unless the flags name them
        let keeps = |flags: &[&str], name: &str| keeps_default_work_station(&f(flags), name);
        assert!(keeps(&["--model", "S38", "--main-store", "8"], "30-00") && keeps(&["--model", "S38"], "30-03"));
        assert!(!keeps(&["--model", "S38", "--station", "30-00=3179-2:2400"], "30-00"));
        assert!(keeps(&["--model", "S38", "--station", "30-00=3179-2:2400"], "30-01"), "the others still move");
        assert!(!keeps(&["--model", "S38", "--remove-station", "30-02"], "30-02"));
        assert!(!keeps(&["--model", "S38", "--remove-work-station-controller", "30"], "30-01"));
        assert!(keeps(&["--model", "S38", "--station", "30-05=5251-11:2325"], "30-00"), "another display leaves 30-00 alone");
        assert!(!keeps(&["--serial", "1", "--station", "0.0=3179-2:9501"], "30-00"), "not a System/38");
    }

    #[test]
    fn an_src_event_posts_its_first_word() {
        let e = |kind: &str, text: &str| Event { step: 1, kind: kind.into(), text: text.into() };
        assert_eq!(e("SRC LIC", "C6004031  [front panel]").src(), Some("C6004031"));
        assert_eq!(e("SRC", "cleared  [front panel]").src(), None);
        assert_eq!(e("CONSOLE", "C6004031").src(), None);
        assert_eq!(e("SRC", "fn11 C9002970  fn12 00000060  [front panel]").src(), Some("C9002970"));
        let parsed = parse_event(r#"{"wall": 0.5, "step": 21499317, "kind": "SRC LIC", "text": "C500E201  [front panel]", "source": "machine"}"#);
        assert_eq!(parsed, Some(e("SRC LIC", "C500E201  [front panel]")).map(|x| Event { step: 21499317, ..x }));
    }

    #[test]
    fn the_stop_is_the_sessions_last_stop_record() {
        let rec = r#"{"wall":807.91,"step":8017106197,"kind":"STOP","class":"GUEST","text":"MACHINE CHECK: HWA pin count underflow of frame 000100 (VA 0000000001000100): 0","block":["== STOP   GUEST     MACHINE CHECK: ..."],"source":"machine"}"#;
        assert_eq!(stop_record(rec).as_deref(), Some("MACHINE CHECK: HWA pin count underflow of frame 000100 (VA 0000000001000100): 0"));
        assert_eq!(stop_record(r#"{"wall":1.0,"step":5,"kind":"SRC","text":"B9003C00","source":"machine"}"#), None);
        assert_eq!(stop_record("not json"), None);
        // a session's events, the STOP record last: found apart from the events read so far
        let dir = std::env::temp_dir().join(format!("solstice-qa-stop-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let events = dir.join("events.jsonl");
        fs::create_dir_all(&dir).unwrap();
        fs::write(&events, format!("{}\n{rec}\n", r#"{"wall":1.0,"step":5,"kind":"SRC","text":"B9003C00","source":"machine"}"#)).unwrap();
        let tail = Tail { machine: dir.clone(), before: None, path: Some(events), offset: 0, partial: Vec::new() };
        assert!(tail.stop_text().is_some_and(|t| t.starts_with("MACHINE CHECK: HWA")));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn exit_statuses_name_the_stop_classes() {
        use solstice_host::process::{exited, killed};
        assert_eq!(Exit::of(exited(4)), Exit::Class(Class::Guest));
        assert_eq!(Exit::of(exited(3)), Exit::Class(Class::Operator));
        assert_eq!(Exit::of(exited(2)), Exit::Status(2));
        if let Some(status) = killed(9) {
            assert_eq!(Exit::of(status), Exit::Signal(9));
        }
    }

    /// A run's events are its own session's: not the session `current` named before it began,
    /// and read as they grow once `current` names the run's.
    #[test]
    fn a_runs_events_are_read_from_its_own_session() {
        use std::io::Write;
        let dir = std::env::temp_dir().join(format!("solstice-qa-tail-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let sessions = dir.join(session::SESSIONS);
        fs::create_dir_all(sessions.join("a")).unwrap();
        fs::create_dir_all(sessions.join("b")).unwrap();
        let record = |text: &str| format!("{{\"step\": 7, \"kind\": \"RUN\", \"text\": \"{text}\"}}\n");
        fs::write(sessions.join("a").join("events.jsonl"), record("the run before")).unwrap();
        session::point_current(&dir, "a").unwrap();
        let mut tail = events_tail(&dir);
        assert!(tail.read().is_empty(), "the session before is not this run's");
        fs::write(sessions.join("b").join("events.jsonl"), record("this run")).unwrap();
        session::point_current(&dir, "b").unwrap();
        let read = tail.read();
        assert_eq!(read.iter().map(|e| (e.step, e.kind.as_str(), e.text.as_str())).collect::<Vec<_>>(), [(7, "RUN", "this run")]);
        fs::OpenOptions::new().append(true).open(sessions.join("b").join("events.jsonl")).unwrap().write_all(record("more").as_bytes()).unwrap();
        assert_eq!(tail.read().len(), 1, "as it grows");
        fs::remove_dir_all(&dir).unwrap();
    }

    /// A kept machine is its declaration, its storage and its printers' jobs: not its sessions,
    /// its lock, its media cache or a DASD image's lock file.
    /// A blank diskette's ImageDisk file at `to`.
    fn diskette(to: &Path) {
        fs::create_dir_all(to.parent().unwrap()).unwrap();
        solstice_media::s38_diskette::blank(to, solstice_formats::imd::Format::TwoD1K, "test").unwrap();
    }

    #[test]
    fn diskettes_are_copied_where_solstice_media_takes_them_back() {
        use solstice_media::s38_diskette;
        let dir = std::env::temp_dir().join(format!("solstice-qa-diskettes-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let media_dir = dir.join("media");
        // a magazine as the media script writes it, unnumbered (name order), and one numbered
        for n in ["SLV1A", "SLV1B", "SLV1C"] {
            diskette(&media_dir.join("M1").join(format!("{n}.imd")));
        }
        diskette(&media_dir.join("M2").join("03-SLV1M.imd"));
        diskette(&media_dir.join("save.imd"));
        let machine = dir.join("machine");
        fs::create_dir_all(machine.join("storage")).unwrap();
        let m = Machine { bin: PathBuf::new(), dir: machine.clone(), console: Reach::Glass(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0)), glasses: Vec::new(), keymaps: Vec::new() };

        m.magazine(Some(Location::M1), Some(&media_dir.join("M1"))).unwrap();
        m.magazine(Some(Location::M2), Some(&media_dir.join("M2"))).unwrap();
        m.magazine(Some(Location::Slot(1)), Some(&media_dir.join("save.imd"))).unwrap();
        let held: Vec<(u8, PathBuf)> = s38_diskette::held(&machine.join("storage")).unwrap().into_iter().map(|h| (h.position, h.path)).collect();
        let d = Path::new(S38_DISKETTES);
        let mut want: Vec<(u8, PathBuf)> = [(1, "M1/01-SLV1A.imd"), (2, "M1/02-SLV1B.imd"), (3, "M1/03-SLV1C.imd"), (13, "M2/03-SLV1M.imd"), (21, "S1/save.imd")].into_iter().map(|(p, f)| (p, machine.join(d).join(f))).collect();
        let mut got = held.clone();
        got.sort();
        want.sort();
        assert_eq!(got, want);

        // the kept magazine loads again with solstice media's own rules, into the same slots
        for (l, from) in [(Location::M1, "M1"), (Location::M2, "M2")] {
            let media::MediaRequest::Diskettes { files, .. } = media::diskette_load(l, &machine.join(d).join(from).display().to_string()).unwrap() else { panic!() };
            let again: Vec<u8> = files.iter().map(|(p, _)| *p).collect();
            let before: Vec<u8> = want.iter().map(|(p, _)| *p).filter(|p| l.holds(*p)).collect();
            assert_eq!(again, before, "{from}");
        }

        // one slot replaced: only its copy goes; then the magazine emptied, then everything
        m.magazine(Some("M1.2".parse().unwrap()), Some(&media_dir.join("save.imd"))).unwrap();
        assert!(machine.join(d).join("M1/02-save.imd").exists() && !machine.join(d).join("M1/02-SLV1B.imd").exists());
        assert!(machine.join(d).join("M1/01-SLV1A.imd").exists());
        m.magazine(Some(Location::M1), None).unwrap();
        assert_eq!(fs::read_dir(machine.join(d).join("M1")).unwrap().count(), 0);
        assert!(s38_diskette::held(&machine.join("storage")).unwrap().iter().all(|h| !Location::M1.holds(h.position)));
        m.magazine(None, None).unwrap();
        assert!(s38_diskette::held(&machine.join("storage")).unwrap().is_empty());
        assert!(!machine.join(d).join("S1/save.imd").exists());

        // in a run: what solstice media is given, a magazine's folder or the one copy
        assert_eq!(m.own_copy(Location::M1, &media_dir.join("M1")).unwrap(), machine.join(d).join("M1"));
        assert_eq!(m.own_copy(Location::Slot(2), &media_dir.join("save.imd")).unwrap(), machine.join(d).join("S2/save.imd"));
        let _ = fs::remove_dir_all(&dir);
    }

    /// One diskette for a whole magazine, its name in upper case: its copy is `01-AIPL.imd`, so
    /// the magazine's folder handed to `solstice media` holds it, and removing the magazine's
    /// copies removes it.
    #[test]
    fn a_magazines_one_diskette_is_copied_as_an_imd_whatever_its_case() {
        let dir = std::env::temp_dir().join(format!("solstice-qa-diskette-case-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        diskette(&dir.join("media").join("AIPL.IMD"));
        let machine = dir.join("machine");
        fs::create_dir_all(machine.join("storage")).unwrap();
        let m = Machine { bin: PathBuf::new(), dir: machine.clone(), console: Reach::Glass(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0)), glasses: Vec::new(), keymaps: Vec::new() };
        let folder = m.own_copy(Location::M1, &dir.join("media").join("AIPL.IMD")).unwrap();
        assert!(folder.join("01-AIPL.imd").exists());
        let media::MediaRequest::Diskettes { files, .. } = media::diskette_load(Location::M1, &folder.display().to_string()).unwrap() else { panic!() };
        assert_eq!(files.iter().map(|(p, _)| *p).collect::<Vec<u8>>(), [1], "the folder holds it, in slot 1");
        m.clear_copies(Location::M1).unwrap();
        assert_eq!(fs::read_dir(&folder).unwrap().count(), 0);
        assert_eq!((imd_name("AIPL.IMD"), imd_name("AIPL"), imd_name("x.imd")), ("AIPL.imd".into(), "AIPL.imd".into(), "x.imd".into()));
        let _ = fs::remove_dir_all(&dir);
    }

    /// The copies an earlier runner left in `storage/diskettes/` itself, named for their places,
    /// go with the places they were for, and only those.
    #[test]
    fn copies_in_the_earlier_flat_layout_go_with_their_places() {
        let dir = std::env::temp_dir().join(format!("solstice-qa-diskette-flat-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let base = dir.join(S38_DISKETTES);
        diskette(&base.join("M1.3-SLV1C.imd"));
        diskette(&base.join("M1-SERVICE").join("SLV1A.imd"));
        diskette(&base.join("M2.4-SLV2D.imd"));
        diskette(&base.join("S1-save.imd"));
        let m = Machine { bin: PathBuf::new(), dir: dir.clone(), console: Reach::Glass(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0)), glasses: Vec::new(), keymaps: Vec::new() };
        m.clear_copies(Location::M1).unwrap();
        assert!(!base.join("M1.3-SLV1C.imd").exists() && !base.join("M1-SERVICE").exists(), "the magazine's slot and folder");
        assert!(base.join("M2.4-SLV2D.imd").exists() && base.join("S1-save.imd").exists(), "the other places' stay");
        m.clear_copies("M2.4".parse().unwrap()).unwrap();
        assert!(!base.join("M2.4-SLV2D.imd").exists());
        m.clear_copies(Location::Slot(1)).unwrap();
        assert!(!base.join("S1-save.imd").exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_kept_machine_is_its_declaration_its_storage_and_its_printers() {
        let dir = std::env::temp_dir().join(format!("solstice-qa-keep-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let (from, to) = (dir.join("from"), dir.join("to"));
        for (path, text) in [
            ("chassis.toml", "format = 2\n"),
            ("storage/dasd0.img", "disk"),
            ("storage/dasd0.img.lock", "pid 1"),
            ("storage/sp-nvram.json", "{}"),
            ("storage/snapshots/snapshot-1/manifest.json", "{}"),
            ("printers/3.0/000001.txt", "a job"),
            ("storage/62PC1.img", "drive 1"),
            ("storage/diskettes/01-slv1a.img", "a diskette"),
            ("sessions/s/operator.log", "a session"),
            ("cache/media/disc", "a disc"),
            (".lock", "pid 1"),
        ] {
            fs::create_dir_all(from.join(path).parent().unwrap()).unwrap();
            fs::write(from.join(path), text).unwrap();
        }
        fs::create_dir_all(&to).unwrap();
        fs::write(to.join("stale"), "replaced").unwrap();
        copy_machine(&from, &to).unwrap();
        let mut copied = Vec::new();
        let mut stack = vec![to.clone()];
        while let Some(d) = stack.pop() {
            for e in fs::read_dir(&d).unwrap() {
                let p = e.unwrap().path();
                if p.is_dir() {
                    stack.push(p);
                } else {
                    copied.push(p.strip_prefix(&to).unwrap().display().to_string());
                }
            }
        }
        copied.sort();
        assert_eq!(
            copied,
            ["chassis.toml", "printers/3.0/000001.txt", "storage/62PC1.img", "storage/dasd0.img", "storage/diskettes/01-slv1a.img", "storage/snapshots/snapshot-1/manifest.json", "storage/sp-nvram.json"]
        );
        assert_eq!(fs::read_to_string(to.join("storage/dasd0.img")).unwrap(), "disk");
        fs::remove_dir_all(&dir).unwrap();
    }

    /// A disk a phase starts from gets the pack's declaration keys, as a fresh machine does: the
    /// copy's declaration changes, the kept disk's does not.
    #[test]
    fn a_disk_a_phase_starts_from_gets_the_packs_keys() {
        let dir = std::env::temp_dir().join(format!("solstice-qa-from-keys-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let (from, to) = (dir.join("from"), dir.join("to"));
        let declared = "format = 2\n\n[machine]\nenvironment = \"simulator\"\n";
        fs::create_dir_all(from.join("storage")).unwrap();
        fs::write(from.join("chassis.toml"), declared).unwrap();
        fs::write(from.join("storage/dasd0.img"), "disk").unwrap();
        copy_machine(&from, &to).unwrap();
        let key = |t: &str, k: &str, v: &str| (t.to_string(), k.to_string(), v.to_string());
        let keys = [key("machine", "environment", "\"hardware\""), key("debug", "api_listen", "\"127.0.0.1:0\""), key("debug", "access", "\"write\"")];
        set_keys(&to, &keys).unwrap();
        assert_eq!(
            fs::read_to_string(to.join("chassis.toml")).unwrap(),
            "format = 2\n\n[machine]\nenvironment = \"hardware\"\n\n[debug]\naccess = \"write\"\napi_listen = \"127.0.0.1:0\"\n"
        );
        assert_eq!(fs::read_to_string(from.join("chassis.toml")).unwrap(), declared, "the kept disk is left alone");
        set_keys(&from, &[]).unwrap();
        assert_eq!(fs::read_to_string(from.join("chassis.toml")).unwrap(), declared, "no keys, no change");
        fs::remove_dir_all(&dir).unwrap();
    }

    /// A disk a phase starts from gets the pack's instruction clock, as a fresh machine does;
    /// `clock wall` leaves the disk's clock alone, and says so when that is an instruction clock.
    #[test]
    fn a_disk_a_phase_starts_from_gets_the_packs_clock() {
        let dir = std::env::temp_dir().join(format!("solstice-qa-from-clock-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let (from, to) = (dir.join("from"), dir.join("to"));
        let declared = "format = 2\n\n[machine]\nenvironment = \"simulator\"\n";
        fs::create_dir_all(from.join("storage")).unwrap();
        fs::write(from.join("chassis.toml"), declared).unwrap();
        copy_machine(&from, &to).unwrap();
        assert_eq!(set_clock_on_disk(&to, &Clock::Wall).unwrap(), None, "a wall pack on a host-clock disk: nothing to say");
        assert_eq!(fs::read_to_string(to.join("chassis.toml")).unwrap(), declared);
        let clock = Clock::Instructions { tod_start: "2026-10-17".into(), rate: Some(8_000_000) };
        let said = set_clock_on_disk(&to, &clock).unwrap().unwrap();
        assert!(said.contains("2026-10-17"), "{said}");
        let text = fs::read_to_string(to.join("chassis.toml")).unwrap();
        assert!(text.contains("[clock]\nsource = \"instructions\"\ntod_start = \"2026-10-17\"\nrate = 8000000\n"), "{text}");
        assert_eq!(fs::read_to_string(from.join("chassis.toml")).unwrap(), declared, "the kept disk is left alone");
        let said = set_clock_on_disk(&to, &Clock::Wall).unwrap().unwrap();
        assert!(said.contains("keeps the instruction clock"), "{said}");
        assert_eq!(fs::read_to_string(to.join("chassis.toml")).unwrap(), text, "wall leaves the disk's clock as it is");
        fs::remove_dir_all(&dir).unwrap();
    }
}

/// A medium for the tape unit, not the optical drive: a tape image, `.tap` (the CISC machine's
/// install media), compressed or not, or an AWSTAPE `.aws`.
pub fn is_tape(location: &str) -> bool {
    let l = location.to_ascii_lowercase();
    [".tap", ".tap.bz2", ".tap.gz", ".tap.xz", ".aws"].iter().any(|x| l.ends_with(x))
}

#[cfg(test)]
mod tape_tests {
    #[test]
    fn a_tape_image_goes_to_the_tape_unit_and_a_disc_to_the_optical_drive() {
        assert!(super::is_tape("V3R2-2924/os400_v3r2master.tap") && super::is_tape("X.TAP.bz2") && super::is_tape("s38/rpg.AWS"));
        assert!(!super::is_tape("V4R4 DemoPkgs/I_BASE_01.iso.bz2"));
    }
}
