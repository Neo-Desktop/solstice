//! `solstice-qa`: run a pack -- a written procedure for a machine -- unattended, and say whether
//! each phase passed.
//!
//!     solstice-qa run PACK [--media ROOT] [--solstice BIN] [--results DIR] [--phases N,N...]
//!                          [--from DIR] [--repeat N] [--isolate]
//!     solstice-qa check PACK
//!
//! `run` makes a fresh machine in a new directory under `--results` (default `qa-results`),
//! runs each phase, and writes `report.html`, `summary.json` and `junit.xml` there and a line
//! of `history.jsonl` beside it.  A pack names its media relative to `--media`, a directory or
//! a URL.  `--phases` runs some phases only; one that starts from a disk an earlier phase kept
//! finds it in `--from` (a run directory's `kept/`).  The media the machine fetches are cached
//! in `RESULTS/cache`, for every run.  `--repeat N` runs the pack N times, each in its own
//! directory, and tallies them.  A run's directory keeps its record -- the report, the summary,
//! the transcripts, the logs -- and loses its machine directory and kept disks when the run is
//! done, unless `--keep`.
//! `--isolate` gives the run a network of its own -- a user and network namespace made by
//! bubblewrap (`bwrap --unshare-net`), with only a loopback -- so the ports a pack names never
//! meet another program's: the media are fetched into the cache first, outside, since nothing
//! inside reaches the network, and the run says how to attach a client from the host (`nsenter`).
//! Not `unshare`: where unprivileged user namespaces are restricted (Ubuntu's AppArmor policy),
//! an ordinary program -- `unshare` among them -- gets one without the capabilities to map its
//! user or bring the loopback up, while `bwrap` has a profile of its own that allows both.
//!
//! Ctrl-C (SIGINT, or SIGTERM) ends a run the way a run ends: the phase under way fails as
//! INTERRUPTED, the machine is stopped, the logs are filed, the report is written, the machine
//! directory is removed unless `--keep`; no phase or run after it begins.
//!
//! Exit status: 0 every phase passed, 1 a phase failed, 2 refused (the pack, the arguments).

use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, Instant};

use solstice_qa::engine::{self, Target};
use solstice_qa::{interrupted, say};
use solstice_qa::machine::{self, Event, Exit, Machine, Run};
use solstice_qa::operator::{InputField, Key, Operator, Snapshot};
use solstice_qa::pack::{self, locate, Built, End, Pack, Slot, Start};
use solstice_qa::report::{elapsed, PhaseReport, RunReport};
use solstice_system::sys::{self, Civil, StopSignal};

/// How long a booted machine has to open its console (a first boot may fetch its disc).
const CONSOLE_PATIENCE: Duration = Duration::from_secs(30 * 60);
/// How long a run outliving its phase has after SIGINT, before it is killed.
const STOP_GRACE: Duration = Duration::from_secs(60);
/// How long the machine has to take a medium it was given.
const MEDIA_PATIENCE: Duration = Duration::from_secs(30);

const USAGE: &str = "usage: solstice-qa run PACK [--media ROOT] [--solstice BIN] [--results DIR] [--phases N,N...] [--from DIR] [--repeat N] [--isolate] [--keep]\n       solstice-qa check PACK\n       solstice-qa summary RUN";
/// Set in the environment of the run `--isolate` starts inside its namespace.
const ISOLATED: &str = "SOLSTICE_QA_ISOLATED";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = match args.first().map(String::as_str) {
        Some("run") => run(&args[1..]),
        Some("check") => check(&args[1..]),
        Some("summary") => summary(&args[1..]),
        _ => {
            eprintln!("{USAGE}");
            2
        }
    };
    ExitCode::from(code)
}

fn read_pack(path: &str) -> Result<Pack, String> {
    let text = fs::read_to_string(path).map_err(|e| format!("{path}: {e}"))?;
    pack::parse(&text).map_err(|e| format!("{path}: {e}"))
}

/// The run's summary as a Markdown table, for a pull request: the phases, each step's
/// findings, and what the run was made with.
fn summary(args: &[String]) -> u8 {
    let [dir] = args else {
        eprintln!("{USAGE}");
        return 2;
    };
    let path = Path::new(dir).join("summary.json");
    let doc = match fs::read_to_string(&path).map_err(|e| e.to_string()).and_then(|t| solstice_formats::json::parse(&t).map_err(|e| e.to_string())) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("solstice-qa: {}: {e}", path.display());
            return 2;
        }
    };
    let text = |k: &str| doc.get(k).and_then(|v| v.as_str()).unwrap_or("").to_string();
    println!("**{}: {}** -- `{}`, {}, started {}", text("release"), text("verdict"), text("pack"), text("solstice"), text("started"));
    println!();
    println!("| phase | | verdict | wall | instructions | ended | failure |");
    println!("|---|---|---|---|---|---|---|");
    let mut findings = Vec::new();
    for p in doc.get("phases").and_then(|v| v.as_array()).unwrap_or(&[]) {
        let t = |k: &str| p.get(k).and_then(|v| v.as_str()).unwrap_or("").to_string();
        let n = |k: &str| p.get(k).and_then(|v| v.as_f64());
        let number = n("phase").map_or(String::new(), |x| format!("{x}"));
        let wall = n("wall_s").map_or(String::new(), |w| format!("{} s", w.floor()));
        let instr = n("last_step").map_or(String::new(), |x| format!("{} M", (x / 1e6).floor()));
        let why = if t("failure").is_empty() { t("refused") } else { t("failure") };
        println!("| {number} | {} | {} | {} | {} | {} | {} |", t("title"), t("verdict"), wall, instr, t("exit"), why.replace('|', "/"));
        for e in p.get("expectations").and_then(|v| v.as_array()).unwrap_or(&[]) {
            let line = e.get("line").and_then(|v| v.as_f64()).map_or(String::new(), |l| format!(", line {l}"));
            let finding = e.get("finding").and_then(|v| v.as_str()).unwrap_or("");
            let failed = if e.get("met").and_then(|v| v.as_bool()) == Some(false) { "EXPECT FAILED: " } else { "" };
            findings.push(format!("phase {number}{line}: {failed}{finding}"));
        }
    }
    if !findings.is_empty() {
        println!();
        for f in findings {
            println!("- {f}");
        }
    }
    0
}

fn check(args: &[String]) -> u8 {
    let [path] = args else {
        eprintln!("{USAGE}");
        return 2;
    };
    match read_pack(path) {
        Ok(p) => {
            println!("{path}: release {}, {} medium(s), {} phase(s)", p.release, p.media.len(), p.phases.len());
            for ph in &p.phases {
                let start = match &ph.start {
                    Start::Boot(b) => match b.keylock {
                        Some(k) => format!("IPL {} keylock {}", b.ipl.letter(), k.letter()),
                        None => format!("rotary switches {}", b.ipl.letter()),
                    },
                    Start::Plugin { .. } => "stands by for the panel".to_string(),
                    Start::Continue { .. } => "continues the run".to_string(),
                };
                let rules = ph.rules.len() + ph.steps.iter().map(|s| s.rules.len()).sum::<usize>();
                println!("  phase {} {:?}: {start}, {} step(s), {rules} rule(s), ends {:?}", ph.number, ph.title, ph.steps.len(), ph.end);
                for d in &ph.besides {
                    let cpa = p.displays.iter().find(|(n, _)| *n == d.name).map_or("?", |(_, a)| a.as_str());
                    let rules = d.rules.len() + d.steps.iter().map(|s| s.rules.len()).sum::<usize>();
                    println!("    display {} ({cpa}): {} step(s), {rules} rule(s)", d.name, d.steps.len());
                }
            }
            0
        }
        Err(e) => {
            eprintln!("{e}");
            2
        }
    }
}

struct Options {
    pack: String,
    media: Option<String>,
    solstice: PathBuf,
    results: PathBuf,
    phases: Option<Vec<u32>>,
    from: Option<PathBuf>,
    repeat: u32,
    isolate: bool,
    /// Keep the machine directory and the kept disks when the run is done.
    keep: bool,
}

fn options(args: &[String]) -> Result<Options, String> {
    let mut o = Options { pack: String::new(), media: None, solstice: default_solstice(), results: PathBuf::from("qa-results"), phases: None, from: None, repeat: 1, isolate: false, keep: false };
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let mut value = |what: &str| it.next().cloned().ok_or_else(|| format!("{a}: {what} expected"));
        match a.as_str() {
            "--media" => o.media = Some(value("a directory or a URL")?),
            "--solstice" => o.solstice = PathBuf::from(value("the solstice program")?),
            "--results" => o.results = PathBuf::from(value("a directory")?),
            "--from" => o.from = Some(PathBuf::from(value("a directory of kept disks")?)),
            "--isolate" => o.isolate = true,
            "--keep" => o.keep = true,
            "--repeat" => {
                let n = value("a number of runs")?;
                o.repeat = n.parse().ok().filter(|&k| k >= 1).ok_or_else(|| format!("--repeat {n}: a number of runs, 1 or more"))?;
            }
            "--phases" => {
                let list = value("N,N...")?;
                let ns: Result<Vec<u32>, _> = list.split(',').map(|n| n.trim().parse()).collect();
                o.phases = Some(ns.map_err(|_| format!("--phases {list}: phase numbers, such as 2,3"))?);
            }
            s if s.starts_with('-') => return Err(format!("{s}: no such option")),
            s if o.pack.is_empty() => o.pack = s.to_string(),
            s => return Err(format!("{s}: one pack at a time")),
        }
    }
    if o.pack.is_empty() {
        return Err("name the pack".into());
    }
    Ok(o)
}

/// `solstice` beside this program, or the one on PATH.
fn default_solstice() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|e| e.parent().map(|d| d.join("solstice")))
        .filter(|p| p.is_file())
        .unwrap_or_else(|| PathBuf::from("solstice"))
}

fn run(args: &[String]) -> u8 {
    let o = match options(args) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("solstice-qa: {e}\n{USAGE}");
            return 2;
        }
    };
    let pack = match read_pack(&o.pack) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("solstice-qa: {e}");
            return 2;
        }
    };
    let values = match pack.resolve(|k| std::env::var(k).ok()) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("solstice-qa: {e}");
            return 2;
        }
    };
    let wanted: Vec<u32> = o.phases.clone().unwrap_or_else(|| pack.phases.iter().map(|p| p.number).collect());
    if let Some(n) = wanted.iter().find(|n| !pack.phases.iter().any(|p| p.number == **n)) {
        eprintln!("solstice-qa: the pack has no phase {n}");
        return 2;
    }
    for (i, p) in pack.phases.iter().enumerate().filter(|(_, p)| wanted.contains(&p.number)) {
        if matches!(p.start, Start::Continue { .. }) && !wanted.contains(&pack.phases[i - 1].number) {
            eprintln!("solstice-qa: phase {} continues phase {}'s run: run phase {} too", p.number, pack.phases[i - 1].number, pack.phases[i - 1].number);
            return 2;
        }
    }
    // every medium the phases use, before a machine is made: the machine takes a disc missing
    // from this host for an empty drive, and a type D power-on is refused two seconds in.  A
    // medium loaded only into a whole magazine may be a directory of diskettes, on this host:
    // one named by URL is fetched as one file, so there it must name a diskette
    let magazines = pack.magazine_media(&wanted);
    for name in pack.media_used(&wanted) {
        let Some(m) = pack.medium(name).filter(|m| m.built.is_none()) else { continue };
        let magazine = magazines.contains(&name);
        match locate(o.media.as_deref(), &m.location) {
            Err(e) => {
                eprintln!("solstice-qa: {e}");
                return 2;
            }
            Ok(path) if solstice_media::medium::is_url(&path) => {
                if magazine && !path.to_ascii_lowercase().ends_with(".imd") {
                    eprintln!("solstice-qa: the medium {name} is a magazine named by URL: a URL names one diskette (an .imd file); a directory of diskettes must be on this host (--media DIR)");
                    return 2;
                }
            }
            Ok(path) if Path::new(&path).is_file() || (magazine && Path::new(&path).is_dir()) => {}
            Ok(path) if Path::new(&path).is_dir() => {
                eprintln!("solstice-qa: the medium {name} is a directory at {path}: only a whole magazine (M1, M2) takes a directory of diskettes");
                return 2;
            }
            Ok(path) => {
                eprintln!("solstice-qa: the medium {name} is not at {path}");
                return 2;
            }
        }
    }
    let solstice = match solstice_host::process::program(&o.solstice).arg("--version").output() {
        Ok(out) if out.status.success() => String::from_utf8_lossy(&out.stdout).lines().next().unwrap_or("").trim().to_string(),
        _ => {
            eprintln!("solstice-qa: {} does not run (name the program with --solstice)", o.solstice.display());
            return 2;
        }
    };
    // the media the phases use, in hand: a medium named by URL is fetched into the results'
    // cache first and the machine given the copy, so that the URL reaches no log; a built
    // medium is built there
    let pack = match media_in_hand(&o, &pack, &wanted) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("solstice-qa: {e}");
            return 2;
        }
    };
    let pack = &pack;
    // from here a stop signal ends the run the way a run ends; under --isolate this program
    // waits for the run inside, which the same Ctrl-C reaches, to end so
    sys::install_stop_signals();
    if o.isolate && std::env::var_os(ISOLATED).is_none() {
        return isolate(&o, pack, &wanted, args);
    }
    let mut tally: Vec<(PathBuf, RunReport)> = Vec::new();
    for k in 1..=o.repeat {
        if o.repeat > 1 {
            say(&format!("\n===== run {k} of {} =====", o.repeat));
        }
        let suffix = if o.repeat > 1 { format!("-r{k}") } else { String::new() };
        let Some((dir, report)) = run_once(&o, pack, &values, &wanted, &solstice, &suffix) else { return 2 };
        if !o.keep {
            // the run's record stays -- the report, the summary, the transcripts and the logs --
            // and its disks go: a machine directory is gigabytes, and runs are many
            for d in ["machine", "kept"] {
                let _ = solstice_host::fs::remove_tree(&dir.join(d));
            }
            say("solstice-qa: the machine and its kept disks are removed (--keep keeps them)");
        }
        tally.push((dir, report));
        if let Some(sig) = interrupted() {
            if k < o.repeat {
                say(&format!("solstice-qa: the program was sent {sig}: no more runs begin"));
            }
            break;
        }
    }
    if o.repeat > 1 {
        let failed: Vec<&(PathBuf, RunReport)> = tally.iter().filter(|(_, r)| !r.passed()).collect();
        let mut text = format!("{} runs of {}: {} PASS, {} FAIL\n", tally.len(), o.pack, tally.len() - failed.len(), failed.len());
        for (dir, r) in &failed {
            let why = r.phases.iter().find(|p| p.verdict() == "FAIL").map_or(String::new(), |p| format!("phase {}: {}", p.number, p.why().unwrap_or_default()));
            text.push_str(&format!("  FAIL {}  {why}\n", dir.display()));
        }
        say(&format!("\n{}", text.trim_end()));
        let stamp = Civil::local(sys::now() as i64).stamp();
        let _ = fs::write(o.results.join(format!("repeat-{}-{stamp}.txt", pack.release)), &text);
    }
    if tally.iter().all(|(_, r)| r.passed()) {
        0
    } else {
        1
    }
}

/// Fetch the media the phases run use into the results' cache, then run again inside a user and
/// network namespace of its own (`bwrap`, which brings its loopback up), and pass its exit status
/// on.
fn isolate(o: &Options, pack: &Pack, wanted: &[u32], args: &[String]) -> u8 {
    match machine::prefetch(pack, o.media.as_deref(), wanted, &o.results) {
        Ok(names) => {
            for name in names {
                say(&format!("solstice-qa: the medium {name} is in the cache"));
            }
        }
        Err(e) => {
            eprintln!("solstice-qa: {e}");
            return 2;
        }
    }
    let Ok(exe) = std::env::current_exe() else {
        eprintln!("solstice-qa: this program's own path is not known");
        return 2;
    };
    let mut child = match solstice_host::tool::Tool::Bwrap
        .command()
        .args(["--dev-bind", "/", "/", "--unshare-net", "--die-with-parent", "--"])
        .arg(&exe)
        .arg("run")
        .args(args)
        .env(ISOLATED, "1")
        .spawn()
    {
        Ok(c) => c,
        Err(e) => {
            eprintln!("solstice-qa: --isolate needs bubblewrap (bwrap): {e}");
            return 2;
        }
    };
    match child.wait() {
        Ok(s) => s.code().map_or(1, |c| c.clamp(0, 255) as u8),
        Err(e) => {
            eprintln!("solstice-qa: the isolated run: {e}");
            1
        }
    }
}

/// The pack with every medium the phases `wanted` use in hand, its location a file: one named
/// by URL is fetched into `RESULTS/cache/media` (the machines' shared cache, where a later run
/// finds it), and a built one is built into `RESULTS/cache/built` from its source.  An error
/// names the medium, never its URL.
fn media_in_hand(o: &Options, pack: &Pack, wanted: &[u32]) -> Result<Pack, String> {
    let mut pack = pack.clone();
    let cache = o.results.join("cache");
    let used: Vec<String> = pack.media_used(wanted).into_iter().map(str::to_string).collect();
    for name in &used {
        let Some(m) = pack.media.iter_mut().find(|m| &m.name == name) else { continue };
        if m.built.is_some() {
            continue;
        }
        let loc = locate(o.media.as_deref(), &m.location)?;
        if !solstice_media::medium::is_url(&loc) {
            continue;
        }
        match solstice_media::medium::fetched(&loc, Some(&cache.join("media"))) {
            Ok((path, note)) => {
                say(&format!("solstice-qa: the medium {name}: {}", if note.contains("already") { "in the cache" } else { "fetched into the cache" }));
                // by its full path, as a built medium is: a relative one would be read as a
                // place under the media URL
                m.location = absolute(&path).display().to_string();
            }
            Err(e) => return Err(format!("the medium {name} could not be fetched: {}", e.message.replace(&loc, &format!("<{name}>")))),
        }
    }
    for name in &used {
        let Some(built) = pack.medium(name).and_then(|m| m.built.clone()) else { continue };
        let dir = cache.join("built");
        fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        let now = Civil::local(sys::now() as i64);
        let out = match &built {
            Built::From(from) => {
                let src = pack.medium(from).map(|m| m.location.clone()).ok_or_else(|| format!("the medium {name} is built from {from}, which the pack does not name"))?;
                let src = locate(o.media.as_deref(), &src)?;
                let out = dir.join(format!("{}-{name}.imd", pack.release));
                let created = format!("{:02}{:02}{:02}", now.year.rem_euclid(100), now.month, now.day);
                let iso = now.iso();
                let time = iso.split('T').nth(1).unwrap_or("00:00:00");
                let stamp = format!("{:02}/{:02}/{:04} {}", now.day, now.month, now.year, &time[..time.len().min(8)]);
                let made = solstice_media::s38_install::write_from_tape(Path::new(&src), &out, &created, &stamp).map_err(|e| format!("the medium {name} could not be built from {from}: {}", e.replace(&src, &format!("<{from}>"))))?;
                say(&format!(
                    "solstice-qa: the medium {name} is built from {from}: the installation diskette, {} bytes, the genesis object's stream of {} bytes and the installer's of {} (the tape's save holds {} objects)",
                    made.bytes.len(),
                    made.streams[0],
                    made.streams[1],
                    made.objects
                ));
                out
            }
            // a reel the guest may write: this process's own, so runs side by side do not share one
            Built::TextTape(ext) => {
                let out = dir.join(format!("{}-{name}-{}.{ext}", pack.release, std::process::id()));
                let created = format!("{:02}{:03}", now.year.rem_euclid(100), day_of_year(&now));
                let w = solstice_media::text_tape::write(&out, &solstice_media::text_tape::default_lines(), &created).map_err(|e| format!("the medium {name} could not be built: {e}"))?;
                say(&format!(
                    "solstice-qa: the medium {name} is built: a standard-labeled reel in {} form, volume {}, file {} of {} text records, {} bytes",
                    if w.aws { "AWSTAPE" } else { "SIMH .tap" },
                    solstice_media::text_tape::VOLUME,
                    solstice_media::text_tape::FILE_ID,
                    w.records,
                    w.bytes
                ));
                out
            }
            Built::Blank(ext) => {
                let out = dir.join(format!("{}-{name}-{}.{ext}", pack.release, std::process::id()));
                fs::write(&out, b"").map_err(|e| format!("the medium {name} could not be built: {}: {e}", out.display()))?;
                say(&format!("solstice-qa: the medium {name} is built: a blank cartridge, {} by its name", if ext == "aws" { "AWSTAPE" } else { "SIMH .tap" }));
                out
            }
            // the machine's own: there when a run has made the machine
            Built::InMachine(_) => continue,
            // a diskette the guest writes: this process's own, as a blank cartridge is
            Built::BlankDiskette(format) => {
                let out = dir.join(format!("{}-{name}-{}.imd", pack.release, std::process::id()));
                let _ = fs::remove_file(&out);
                let iso = now.iso();
                let time = iso.split('T').nth(1).unwrap_or("00:00:00");
                let stamp = format!("{:02}/{:02}/{:04} {}", now.day, now.month, now.year, &time[..time.len().min(8)]);
                solstice_media::s38_diskette::blank(&out, *format, &stamp).map_err(|e| format!("the medium {name} could not be built: {e}"))?;
                say(&format!("solstice-qa: the medium {name} is built: a blank diskette, format {}, as an ImageDisk file", format.name()));
                out
            }
        };
        if let Some(m) = pack.media.iter_mut().find(|m| &m.name == name) {
            m.location = absolute(&out).display().to_string();
        }
    }
    Ok(pack)
}

/// The day of the year, 1-366, for a tape label's ` yyddd`.
fn day_of_year(c: &Civil) -> u32 {
    let leap = c.year % 4 == 0 && (c.year % 100 != 0 || c.year % 400 == 0);
    let before: [u32; 12] = [0, 31, 59, 90, 120, 151, 181, 212, 243, 273, 304, 334];
    before[(c.month as usize).clamp(1, 12) - 1] + c.day + u32::from(leap && c.month > 2)
}

/// One run of the pack in its own directory: (the directory, what happened); `None` refused.
fn run_once(o: &Options, pack: &Pack, values: &std::collections::BTreeMap<String, String>, wanted: &[u32], solstice: &str, suffix: &str) -> Option<(PathBuf, RunReport)> {
    let started = Civil::local(sys::now() as i64);
    let cache = o.results.join("cache");
    let made = fs::create_dir_all(&o.results).and_then(|_| fs::create_dir_all(&cache)).and_then(|_| {
        // a directory of its own, even for runs begun in the same second
        let base = format!("{}-{}{suffix}", pack.release, started.stamp());
        let mut k = 1;
        loop {
            let dir = o.results.join(if k == 1 { base.clone() } else { format!("{base}-{k}") });
            match fs::create_dir(&dir) {
                Ok(()) => return Ok(dir),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && k < 100 => k += 1,
                Err(e) => return Err(e),
            }
        }
    });
    let dir = match made {
        Ok(d) => d,
        Err(e) => {
            eprintln!("solstice-qa: {}: {e}", o.results.display());
            return None;
        }
    };
    if let Err(e) = fs::create_dir_all(&dir) {
        eprintln!("solstice-qa: {}: {e}", dir.display());
        return None;
    }
    let (dir, cache) = (absolute(&dir), absolute(&cache));
    say(&format!("solstice-qa: {} ({}), {solstice}", o.pack, pack.release));
    say(&format!("solstice-qa: the run's directory is {}", dir.display()));

    let mut report = RunReport {
        pack: Path::new(&o.pack).file_name().map_or(o.pack.clone(), |n| n.to_string_lossy().to_string()),
        release: pack.release.clone(),
        started: started.iso(),
        solstice: solstice.to_string(),
        media: pack.media.iter().map(|m| (m.name.clone(), m.location.clone())).collect(),
        phases: Vec::new(),
    };
    let machine_dir = dir.join("machine");
    let mut machine: Option<Machine> = None;
    // a run a phase left going for the next (end continue), and the phase directories it has
    // served: the one that booted it first, where its logs go when it ends
    let mut going: Option<Attended> = None;
    let mut served: Vec<PathBuf> = Vec::new();
    let mut failed = false;
    let selected: Vec<&pack::Phase> = pack.phases.iter().filter(|p| wanted.contains(&p.number)).collect();
    for (i, phase) in selected.iter().enumerate() {
        let mut pr = PhaseReport { number: phase.number, title: phase.title.clone(), outcome: None, refused: None, kept: None, keep_failed: None, goes_on: false, standby: false };
        if failed {
            report.phases.push(pr);
            continue;
        }
        if let Some(sig) = interrupted() {
            let why = format!("the program was sent {sig} before the phase began");
            say(&format!("phase {}: FAIL: {why}", phase.number));
            pr.refused = Some(why);
            report.phases.push(pr);
            failed = true;
            continue;
        }
        say(&format!("\n== phase {} {} ==", phase.number, phase.title));
        // the machine: made fresh, or the disk this phase starts from
        let fresh = machine.is_none() && phase.from.is_none();
        let got = match (&machine, &phase.from) {
            (Some(_), None) => Ok(()),
            (None, None) => init_flags(pack, o.media.as_deref())
                .and_then(|flags| Machine::init(&o.solstice, &machine_dir, &flags, &pack.clock, &pack.chassis))
                .map(|m| machine = Some(m)),
            // the disk a phase starts from: the one this run kept, else the one --from holds
            (_, Some(name)) => {
                let kept = Some(dir.join("kept").join(name)).filter(|k| k.is_dir()).or_else(|| o.from.as_ref().map(|f| f.join(name)));
                match kept.filter(|k| k.is_dir()) {
                    // the pack's declaration keys and its clock, set on the copy as on a fresh machine
                    Some(k) => machine::copy_machine(&k, &machine_dir)
                        .and_then(|()| machine::set_keys(&machine_dir, &pack.chassis))
                        .map(|()| {
                            if !pack.chassis.is_empty() {
                                say(&format!("phase {}: {} chassis key(s) set on the disk's declaration", phase.number, pack.chassis.len()));
                            }
                        })
                        .and_then(|()| machine::set_clock_on_disk(&machine_dir, &pack.clock))
                        .map(|said| {
                            if let Some(said) = said {
                                say(&format!("phase {}: {said}", phase.number));
                            }
                        })
                        .and_then(|()| Machine::adopt(&o.solstice, &machine_dir))
                        .map(|m| machine = Some(m)),
                    None => Err(format!("phase {} starts from the disk kept as {name:?}: name a directory holding it with --from", phase.number)),
                }
            }
        };
        if let Err(e) = got.and_then(|()| share_cache(&machine_dir, &cache)) {
            say(&format!("phase {}: REFUSED: {e}", phase.number));
            pr.refused = Some(e);
            report.phases.push(pr);
            failed = true;
            continue;
        }
        let m = machine.as_ref().expect("made above");
        // a System/38's drives, new with the machine; its magazine, set before the boot
        let set_up = match (fresh, pack.drives) {
            (true, Some(n)) => m.new_drives(n, pack.dfc, pack.dfc_units).map(|()| say(&format!("phase {}: {n} new 62PC drive(s){}", phase.number, pack.dfc.map(|d| format!(" and {} new {d}(s)", pack.dfc_units)).unwrap_or_default()))),
            _ => Ok(()),
        }
        .and_then(|()| {
            for slot in &phase.diskettes {
                match slot {
                    Slot::EjectAll => {
                        m.magazine(None, None)?;
                        say(&format!("phase {}: the magazine emptied", phase.number));
                    }
                    Slot::Eject(l) => {
                        m.magazine(Some(*l), None)?;
                        say(&format!("phase {}: {l} emptied", phase.number));
                    }
                    Slot::Load(l, name) => {
                        let loc = pack.medium(name).map(|md| md.location.clone()).ok_or_else(|| format!("no medium {name:?}"))?;
                        let path = locate(o.media.as_deref(), &loc)?;
                        m.magazine(Some(*l), Some(Path::new(&path))).map_err(|e| e.replace(&path, &format!("<{name}>")))?;
                        say(&format!("phase {}: the diskette(s) {name} in {l}", phase.number));
                    }
                }
            }
            Ok(())
        });
        if let Err(e) = set_up {
            say(&format!("phase {}: REFUSED: {e}", phase.number));
            pr.refused = Some(e);
            report.phases.push(pr);
            failed = true;
            continue;
        }
        let pdir = dir.join(format!("phase-{}", phase.number));
        let _ = fs::create_dir_all(&pdir);
        let t0 = Instant::now();
        // the run: booted for this phase, or the one the phase before it left going
        let att = match &phase.start {
            Start::Continue { .. } => match going.take() {
                Some(a) => {
                    say(&format!("phase {}: carries on in the run phase {} left going", phase.number, selected[i - 1].number));
                    if a.console.snapshot().closed.is_some() {
                        // the console went with the power: attach it again
                        let Attended { run, console } = a;
                        console.close();
                        attach(m, run, &pdir, phase.number)
                    } else {
                        a.console.transcript_to(File::create(pdir.join("console.txt")).ok());
                        Ok(a)
                    }
                }
                None => Err(Ended::from(format!("phase {} continues a run, and none is going", phase.number))),
            },
            Start::Boot(b) => {
                served.clear();
                say_disc(phase.number, b.disc.as_deref(), pack);
                let disc = b.disc.as_deref().map(|d| locate(o.media.as_deref(), &pack.medium(d).expect("checked").location)).transpose();
                disc.and_then(|d| m.boot(b, d.as_deref(), &pdir.join("boot.out"))).map_err(Ended::from).and_then(|run| attach(m, run, &pdir, phase.number))
            }
            Start::Plugin { disc, .. } => {
                served.clear();
                say_disc(phase.number, disc.as_deref(), pack);
                let disc = disc.as_deref().map(|d| locate(o.media.as_deref(), &pack.medium(d).expect("checked").location)).transpose();
                disc.and_then(|d| m.plugin(d.as_deref(), &pdir.join("boot.out"))).map_err(Ended::from).and_then(|run| attach(m, run, &pdir, phase.number))
            }
        };
        served.push(pdir.clone());
        let mut att = match att {
            Ok(a) => a,
            // a run that ends before its console answers is what a phase with no step and
            // `end exit CLASS` expects, when it ended in that class
            Err(Ended { exit: Some(exit), stop, .. }) if phase.steps.is_empty() && matches!(&phase.end, End::Exit(c, says) if engine::exited_as(*c, says.as_deref(), exit, stop.as_deref()).is_ok()) => {
                say(&format!("phase {}: the run ended, {exit}, before its console answered: as the pack says, with no step to wait for", phase.number));
                say(&format!("phase {}: PASS in {}, {exit}", phase.number, elapsed(t0.elapsed())));
                file_logs(m, &served);
                if let Some(k) = &phase.keep {
                    failed |= !keep_disk(m, &dir, phase.number, k, &mut pr);
                }
                pr.outcome = Some(engine::Outcome { steps: Vec::new(), failure: None, expectations: Vec::new(), exit: Some(exit), stop, wall: t0.elapsed(), last_step: 0, srcs: Vec::new() });
                report.phases.push(pr);
                continue;
            }
            // a run that ended otherwise: the phase's outcome, so the report gives its exit and
            // its stop with the failure
            Err(Ended { why, exit: Some(exit), stop }) => {
                let message = match &phase.end {
                    End::Exit(c, says) if phase.steps.is_empty() => engine::exited_as(*c, says.as_deref(), exit, stop.as_deref()).err().unwrap_or(why),
                    _ => why,
                };
                let failure = engine::Failure { kind: engine::FailKind::Stopped, message, line: phase.line, screen: Vec::new() };
                say(&format!("phase {}: FAIL after {}: {failure}", phase.number, elapsed(t0.elapsed())));
                file_logs(m, &served);
                pr.outcome = Some(engine::Outcome { steps: Vec::new(), failure: Some(failure), expectations: Vec::new(), exit: Some(exit), stop, wall: t0.elapsed(), last_step: 0, srcs: Vec::new() });
                report.phases.push(pr);
                failed = true;
                continue;
            }
            Err(Ended { why: e, .. }) => {
                say(&format!("phase {}: FAIL: {e}", phase.number));
                file_logs(m, &served);
                pr.refused = Some(e);
                report.phases.push(pr);
                failed = true;
                continue;
            }
        };
        let number = phase.number;
        let mut out = {
            let parts = Parts::default();
            std::thread::scope(|sc| {
                let besides: Vec<_> = phase
                    .besides
                    .iter()
                    .map(|d| {
                        let (parts, pdir) = (&parts, pdir.clone());
                        sc.spawn(move || {
                            let part = beside(m, pack, phase, d, values, t0, &pdir, parts);
                            parts.done.lock().unwrap_or_else(|e| e.into_inner()).push((d.name.clone(), part.as_ref().is_ok_and(|out| out.failure.is_none())));
                            part
                        })
                    })
                    .collect();
                let mut live = Live { machine: m, att: &mut att, pack, root: o.media.clone(), phase, parts: &parts };
                let mut out = engine::run_phase(phase, values, pack.grace, t0, &mut live, &mut |line| say(&format!("phase {number}: {line}")));
                *parts.ended.lock().unwrap_or_else(|e| e.into_inner()) = out.exit;
                // the console's part is the run's path: where it went wrong the displays' parts
                // have nothing left to wait for
                parts.console_failed.store(out.failure.is_some(), std::sync::atomic::Ordering::SeqCst);
                for (d, h) in phase.besides.iter().zip(besides) {
                    let part = h.join().unwrap_or_else(|_| Err(format!("display {}: its operator panicked", d.name)));
                    fold_beside(&mut out, &d.name, d.line, part);
                }
                out
            })
        };
        // a phase whose expectations did not all hold still went the pack's way: the machine
        // is where the next phase expects it, and the run goes on
        let completed = out.completed();
        let ended = match (out.exit, &out.stop) {
            (None, _) => "the run goes on".to_string(),
            (Some(e), None) => e.to_string(),
            (Some(e), Some(stop)) => format!("{e}: {stop}"),
        };
        match (&out.failure, out.unmet().count()) {
            (None, 0) => say(&format!("phase {}: PASS in {}, {ended}", phase.number, elapsed(t0.elapsed()))),
            (None, n) => {
                let them = if n == 1 { "1 expectation".to_string() } else { format!("{n} expectations") };
                say(&format!("phase {}: FAIL in {}, {ended}: {them} did not hold", phase.number, elapsed(t0.elapsed())));
                for f in out.unmet() {
                    say(&format!("  {f}"));
                }
            }
            (Some(f), _) => {
                say(&format!("phase {}: FAIL after {}: {f}", phase.number, elapsed(t0.elapsed())));
                for row in &f.screen {
                    say(&format!("  |{row}"));
                }
            }
        }
        let next_continues = selected.get(i + 1).is_some_and(|q| matches!(q.start, Start::Continue { .. }));
        let goes_on = matches!(phase.end, End::Continue | End::Standby);
        // a machine standing by is quiet: its disk can be kept before the run goes on
        if completed && phase.end == End::Standby {
            pr.standby = true;
            if let Some(k) = &phase.keep {
                failed |= !keep_disk(m, &dir, phase.number, k, &mut pr);
            }
        }
        if completed && goes_on && next_continues {
            pr.goes_on = true;
            going = Some(att);
        } else {
            if goes_on && completed {
                say(&format!("phase {}: no phase run here continues it: the run is stopped", phase.number));
            }
            let (ended, stop) = att.finish();
            if !completed {
                // a phase cut short: how the run it stopped ended, once it has
                out.exit = out.exit.or(ended);
                out.stop = out.stop.or(stop);
            }
            file_logs(m, &served);
            if completed && phase.end != End::Standby {
                if let Some(k) = &phase.keep {
                    failed |= !keep_disk(m, &dir, phase.number, k, &mut pr);
                }
            }
        }
        failed |= !completed;
        pr.outcome = Some(out);
        report.phases.push(pr);
    }
    if let (Some(a), Some(m)) = (going.take(), machine.as_ref()) {
        a.finish();
        file_logs(m, &served);
    }
    if let Err(e) = report.write(&dir, &absolute(&o.results)) {
        eprintln!("solstice-qa: the report: {e}");
    }
    say(&format!("\nsolstice-qa: {} -- {}", report.verdict(), dir.join("report.html").display()));
    Some((dir, report))
}

/// Keep the machine's disk as `kept/NAME` in the run's directory `dir`, for a later phase's
/// `from`, and record it in `pr`.  A disk that could not be kept fails the phase: a phase that
/// starts from it would otherwise fail far from the cause.  Whether it was kept.
fn keep_disk(m: &Machine, dir: &Path, phase: u32, name: &str, pr: &mut PhaseReport) -> bool {
    match m.keep(&dir.join("kept").join(name)) {
        Ok(()) => {
            say(&format!("phase {phase}: the disk is kept as kept/{name}"));
            pr.kept = Some(name.to_string());
            true
        }
        Err(e) => {
            let why = format!("the disk could not be kept as kept/{name}: {e}");
            say(&format!("phase {phase}: FAIL: {why}"));
            pr.keep_failed = Some(why);
            false
        }
    }
}

/// The machine directory's media cache is the results' one, shared by every run.
fn share_cache(machine: &Path, cache: &Path) -> Result<(), String> {
    let link = machine.join("cache");
    if fs::symlink_metadata(&link).is_ok_and(|m| m.file_type().is_symlink()) {
        return Ok(());
    }
    if link.is_dir() {
        // what init made: move anything in it into the shared cache
        if let Ok(entries) = fs::read_dir(&link) {
            for e in entries.flatten() {
                let to = cache.join(e.file_name());
                if !to.exists() {
                    let _ = fs::rename(e.path(), to);
                }
            }
        }
        solstice_host::fs::remove_tree(&link).map_err(|e| format!("{}: {e}", link.display()))?;
    }
    solstice_host::fs::symlink(cache, &link).map_err(|e| format!("{}: {e}", link.display()))
}

fn absolute(p: &Path) -> PathBuf {
    fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf())
}

/// A booted machine and the operator at its console.
struct Attended {
    run: Run,
    console: Operator,
}

impl Attended {
    /// Hang up, and stop the run if it is still going: how it ended, and its STOP record's text.
    fn finish(self) -> (Option<Exit>, Option<String>) {
        let Attended { mut run, console } = self;
        console.close();
        run.stop(STOP_GRACE);
        (run.exited(), run.stop_text())
    }
}

/// The pack's `machine` flags for `solstice init`, a `$NAME` that names a medium replaced by its
/// location (`--factory-from $lic`: the CISC machine's factory load source is built from its install
/// tape).
fn init_flags(pack: &Pack, root: Option<&str>) -> Result<Vec<String>, String> {
    pack.init
        .iter()
        .map(|f| match f.strip_prefix('$').and_then(|n| pack.medium(n)) {
            Some(m) => locate(root, &m.location),
            None => Ok(f.clone()),
        })
        .collect()
}

/// The disc a phase starts with in the drive, by its name and the location the pack writes.
fn say_disc(number: u32, disc: Option<&str>, pack: &Pack) {
    if let Some(d) = disc {
        let at = pack.medium(d).map_or(String::new(), |m| format!(" ({})", m.location));
        say(&format!("phase {number}: the disc in the drive: {d}{at}"));
    }
}

/// Why the operator could not attach: the words, and how the run ended if it had, with its
/// STOP record's text.
struct Ended {
    why: String,
    exit: Option<Exit>,
    stop: Option<String>,
}

impl From<String> for Ended {
    fn from(why: String) -> Ended {
        Ended { why, exit: None, stop: None }
    }
}

/// The operator attached to a booted machine's console, its transcript in `pdir`.
fn attach(m: &Machine, mut run: Run, pdir: &Path, number: u32) -> Result<Attended, Ended> {
    let deadline = Instant::now() + CONSOLE_PATIENCE;
    loop {
        let transcript = File::create(pdir.join("console.txt")).ok();
        match Operator::connect(m.console(), m.keymap(None), transcript, Duration::from_secs(2)) {
            Ok(console) => {
                say(&format!("phase {number}: the console is attached"));
                if std::env::var_os(ISOLATED).is_some() {
                    say(&format!(
                        "phase {number}: the run's network is its own; to attach a client from the host: nsenter -t {} -U -n --preserve-credentials CLIENT {}",
                        std::process::id(),
                        m.console().addr()
                    ));
                }
                return Ok(Attended { run, console });
            }
            Err(e) => {
                if let Some(sig) = interrupted() {
                    run.stop(STOP_GRACE);
                    return Err(format!("the program was sent {sig} before the console answered").into());
                }
                if let Some(exit) = run.exited() {
                    let stop = run.stop_text();
                    let said = stop.as_deref().map(|t| format!(": {t}")).unwrap_or_default();
                    return Err(Ended { why: format!("the run ended, {exit}{said}, before its console answered (see boot.out)"), exit: Some(exit), stop });
                }
                if Instant::now() >= deadline {
                    run.kill();
                    return Err(format!("the console at {} never answered: {e}", m.console().addr()).into());
                }
            }
        }
    }
}

/// The ended run's logs, from its session (the machine's last) into the first of the phase
/// directories it served, as links where the host can make them, else copies; the others link
/// to them.
fn file_logs(m: &Machine, served: &[PathBuf]) {
    let Some((home, rest)) = served.split_first() else { return };
    let Some(session) = solstice_system::session::current(m.dir()) else { return };
    for name in machine::RUN_LOGS {
        let (from, to) = (session.join(name), home.join(name));
        if fs::hard_link(&from, &to).is_err() {
            let _ = fs::copy(&from, &to);
        }
    }
    let home_name = home.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    for d in rest {
        for name in machine::RUN_LOGS.iter().copied().chain(["boot.out"]) {
            let _ = solstice_host::fs::symlink(format!("../{home_name}/{name}"), d.join(name));
        }
    }
}

/// A display's part of a phase (`with NAME`), at its own terminal, beside the console's: its
/// outcome, or why its operator could not attach.
#[allow(clippy::too_many_arguments)]
fn beside(m: &Machine, pack: &Pack, phase: &pack::Phase, d: &pack::Beside, values: &std::collections::BTreeMap<String, String>, t0: Instant, pdir: &Path, parts: &Parts) -> Result<engine::Outcome, String> {
    let cpa = &pack.displays.iter().find(|(n, _)| *n == d.name).expect("checked: declared").1;
    let at = m.glass(cpa)?;
    let deadline = t0 + phase.budget;
    let op = loop {
        let transcript = File::create(pdir.join(format!("display-{}.txt", d.name))).ok();
        match Operator::connect(&machine::Reach::Glass(at), m.keymap(Some(cpa)), transcript, Duration::from_secs(2)) {
            Ok(op) => break op,
            Err(e) => {
                if parts.ended.lock().unwrap_or_else(|e| e.into_inner()).is_some() || parts.console_failed.load(std::sync::atomic::Ordering::SeqCst) || Instant::now() >= deadline || interrupted().is_some() {
                    return Err(format!("display {} ({cpa}): its terminal at {at} never answered: {e}", d.name));
                }
                std::thread::sleep(Duration::from_secs(1));
            }
        }
    };
    say(&format!("phase {}: display {} ({cpa}) is attached", phase.number, d.name));
    let part = pack::Phase { rules: d.rules.clone(), waits: d.waits.clone(), steps: d.steps.clone(), besides: Vec::new(), fails: Vec::new(), start_actions: Vec::new(), end: End::Continue, keep: None, ..phase.clone() };
    let mut target = AtDisplay { op, machine: m, phase, parts };
    let (number, name) = (phase.number, d.name.clone());
    let out = engine::run_phase(&part, values, pack.grace, t0, &mut target, &mut |line| say(&format!("phase {number}: [{name}] {line}")));
    target.op.close();
    Ok(out)
}

/// A display's part folded into the phase's outcome: its steps, named by the display, and its
/// failure and expectations as expectations of the phase -- a display's part going wrong is a
/// check that did not hold; the console's part is the run's path.
fn fold_beside(out: &mut engine::Outcome, name: &str, line: usize, part: Result<engine::Outcome, String>) {
    let unmet = |message: String, line: usize, screen: Vec<String>| engine::Expectation { step: None, found: engine::Found::Unmet(engine::Failure { kind: engine::FailKind::Action, message, line, screen }) };
    match part {
        Err(why) => out.expectations.push(unmet(why, line, Vec::new())),
        Ok(p) => {
            out.steps.extend(p.steps.into_iter().map(|mut s| {
                s.goal = format!("[{name}] {}", s.goal);
                s
            }));
            for mut e in p.expectations {
                if let engine::Found::Unmet(f) = &mut e.found {
                    f.message = format!("display {name}: {}", f.message);
                }
                e.step = None;
                out.expectations.push(e);
            }
            if let Some(f) = p.failure {
                out.expectations.push(unmet(format!("display {name}: {}", f.message), f.line, f.screen));
            }
        }
    }
}

/// The operator at one of the other displays: its screens and keys; the machine's events are
/// the console's part's, and the run's end is the one that part saw.
struct AtDisplay<'a> {
    op: Operator,
    machine: &'a Machine,
    phase: &'a pack::Phase,
    parts: &'a Parts,
}

/// What the parts of a phase tell each other: the run's end as the console's part saw it, that
/// the console's part went wrong, and the displays whose parts are done, each with whether it did its steps without failing.
#[derive(Default)]
struct Parts {
    ended: std::sync::Mutex<Option<Exit>>,
    console_failed: std::sync::atomic::AtomicBool,
    done: std::sync::Mutex<Vec<(String, bool)>>,
}

impl Parts {
    fn done(&self, phase: &pack::Phase, name: &str) -> Option<Option<bool>> {
        phase.besides.iter().any(|d| d.name == name).then(|| self.done.lock().unwrap_or_else(|e| e.into_inner()).iter().find(|(n, _)| n == name).map(|(_, ok)| *ok))
    }
}

impl Target for AtDisplay<'_> {
    fn snapshot(&self) -> Snapshot {
        self.op.snapshot()
    }

    fn wait(&self, frame: u64, timeout: Duration) {
        self.op.wait_frame(frame, timeout);
    }

    fn press(&mut self, key: Key, typed: &[(InputField, String)]) -> Result<(), String> {
        self.op.press(key, typed)
    }

    fn events(&mut self) -> Vec<Event> {
        Vec::new()
    }

    fn exited(&mut self) -> Option<Exit> {
        *self.parts.ended.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn abandoned(&self) -> Option<String> {
        self.parts.console_failed.load(std::sync::atomic::Ordering::SeqCst).then(|| "the console's part went wrong: this display's part ends with it".to_string())
    }

    fn part_done(&self, name: &str) -> Option<Option<bool>> {
        self.parts.done(self.phase, name)
    }

    fn interrupt(&mut self) -> Result<(), String> {
        Err("a display's part does not stop the run: the console's does".into())
    }

    fn media_load(&mut self, _name: &str) -> Result<(), String> {
        Err("media: the console's part loads media, not a display's".into())
    }

    fn media_eject(&mut self) -> Result<(), String> {
        Err("media: the console's part ejects media, not a display's".into())
    }

    fn media_diskette(&mut self, _place: &str, _name: Option<&str>) -> Result<(), String> {
        Err("media: the console's part changes diskettes, not a display's".into())
    }

    fn panel(&mut self, _words: &[String]) -> Result<(), String> {
        Err("panel: the console's part works the panel, not a display's".into())
    }

    fn read_file(&self, path: &str) -> Result<String, String> {
        let p = self.machine.dir().join(path);
        fs::read(&p).map(|b| String::from_utf8_lossy(&b).into_owned()).map_err(|e| format!("{path}: {e}"))
    }

    fn interrupted(&self) -> Option<StopSignal> {
        interrupted()
    }
}

/// The machine and its console, as the engine operates them.
struct Live<'a> {
    machine: &'a Machine,
    att: &'a mut Attended,
    pack: &'a Pack,
    root: Option<String>,
    phase: &'a pack::Phase,
    parts: &'a Parts,
}

impl Target for Live<'_> {
    fn snapshot(&self) -> Snapshot {
        self.att.console.snapshot()
    }

    fn part_done(&self, name: &str) -> Option<Option<bool>> {
        self.parts.done(self.phase, name)
    }

    fn read_file(&self, path: &str) -> Result<String, String> {
        let p = self.machine.dir().join(path);
        fs::read(&p).map(|b| String::from_utf8_lossy(&b).into_owned()).map_err(|e| format!("{path}: {e}"))
    }

    fn wait(&self, frame: u64, timeout: Duration) {
        self.att.console.wait_frame(frame, timeout);
    }

    fn press(&mut self, key: Key, typed: &[(InputField, String)]) -> Result<(), String> {
        self.att.console.press(key, typed)
    }

    fn events(&mut self) -> Vec<Event> {
        self.att.run.events()
    }

    fn exited(&mut self) -> Option<Exit> {
        self.att.run.exited()
    }

    fn stop_text(&mut self) -> Option<String> {
        self.att.run.stop_text()
    }

    fn interrupt(&mut self) -> Result<(), String> {
        self.att.run.interrupt()
    }

    /// `solstice media load` returns when the request is put, and the machine takes it on its
    /// next look (every half second); the next key must find the medium in, so this waits for
    /// `media.current` to change.
    fn media_load(&mut self, name: &str) -> Result<(), String> {
        let m = self.pack.medium(name).ok_or_else(|| format!("no medium {name:?}"))?;
        let loc = match m.in_machine() {
            // the machine's own file, as its init left it
            Some(path) => {
                let file = self.machine.dir().join(path);
                if !file.is_file() {
                    return Err(format!("media load {name}: the machine holds no {path} (its `init` made none)"));
                }
                file.display().to_string()
            }
            None => locate(self.root.as_deref(), &m.location)?,
        };
        let dir = self.machine.dir().to_path_buf();
        let current = move || solstice_system::session::current(&dir).and_then(|s| fs::read_to_string(s.join("media.current")).ok()).unwrap_or_default();
        let before = current();
        self.machine.media_load(&loc).map(|_| ()).map_err(|e| e.replace(&loc, &format!("<{name}>")))?;
        let patience = Instant::now() + MEDIA_PATIENCE;
        while Instant::now() < patience && interrupted().is_none() {
            if current() != before {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        Err(format!("media load {name}: the machine did not take the medium within {} s", MEDIA_PATIENCE.as_secs()))
    }

    fn media_eject(&mut self) -> Result<(), String> {
        self.machine.media_eject().map(|_| ())
    }

    /// The medium is copied into the machine first (`Machine::own_copy`), so the system writes
    /// to the copy and the pack's media stay as they are.  `solstice media --diskette` returns
    /// once the machine has taken the change (or, stood by, has made it).
    fn media_diskette(&mut self, place: &str, name: Option<&str>) -> Result<(), String> {
        let Some(name) = name else {
            // the place emptied, then the runner's copies for it removed, as the phase's
            // `diskette PLACE out` removes them: a kept machine holds only what it holds
            let location: solstice_system::media::Location = place.parse()?;
            self.machine.media_diskette(place, None)?;
            return self.machine.clear_copies(location);
        };
        let m = self.pack.medium(name).ok_or_else(|| format!("no medium {name:?}"))?;
        if let Some(path) = m.in_machine() {
            return Err(format!("media diskette {place} {name}: the medium is in the machine ({path}); `media load {name}` takes it"));
        }
        let loc = locate(self.root.as_deref(), &m.location)?;
        let location: solstice_system::media::Location = place.parse()?;
        let copy = self.machine.own_copy(location, Path::new(&loc)).map_err(|e| e.replace(&loc, &format!("<{name}>")))?;
        let copy = copy.display().to_string();
        self.machine.media_diskette(place, Some(&copy)).map(|_| ()).map_err(|e| e.replace(&copy, &format!("<{name}>")))
    }

    fn panel(&mut self, words: &[String]) -> Result<(), String> {
        self.machine.panel(words).map(|_| ())
    }

    fn medium_location(&self, name: &str) -> Option<String> {
        self.pack.medium(name).map(|m| m.in_machine().map_or_else(|| m.location.clone(), |path| format!("the machine's {path}")))
    }

    fn interrupted(&self) -> Option<StopSignal> {
        interrupted()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// docs/testing.md gives this program's flags: each one is in the usage.
    #[test]
    fn every_flag_testing_md_gives_is_the_programs() {
        let page = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/testing.md");
        let text = fs::read_to_string(&page).expect("docs/testing.md reads");
        let mut checked = 0;
        for line in text.lines().filter(|l| l.trim_start().starts_with("| `--") || l.trim_start().starts_with("solstice-qa ")) {
            for word in line.split(|c: char| c.is_whitespace() || "`|[]=,;()".contains(c)).filter(|w| w.len() > 2 && w.starts_with("--")) {
                checked += 1;
                assert!(USAGE.contains(&format!("{word} ")) || USAGE.contains(&format!("{word}]")), "docs/testing.md gives {word}, which the program does not take: {line}");
            }
        }
        assert!(checked >= 5, "the flags were found: {checked}");
    }

    /// A medium named by URL, fetched into a results directory given by a relative path, is
    /// named afterwards by the copy's full path, which `locate` gives back as it is, and not by
    /// a relative one, which it would put under the media URL.
    #[test]
    fn a_fetched_medium_is_named_by_its_full_path() {
        let root = "https://media.example/os400";
        let results = PathBuf::from(format!("../target/qa-fetched-medium-{}", std::process::id()));
        assert!(results.is_relative());
        // the copy already in the cache, as a run with this URL left it: nothing is fetched
        let url = format!("{root}/V9/disc.iso");
        let cache = results.join("cache").join("media");
        fs::create_dir_all(&cache).expect("the cache is made");
        let sha = solstice_formats::sha256::hex(&solstice_formats::sha256::digest(url.as_bytes()));
        fs::write(cache.join(format!("{sha}-disc.iso")), b"").expect("the copy is written");

        let pack = pack::parse("release TEST1\nmedia disc = \"V9/disc.iso\"\nmachine --serial 10-12345\n\nphase 1 \"first\"\n  boot D M disc\n  step \"Menu\"\n    key enter\n  end stop OPERATOR\n").expect("the pack parses");
        let o = Options { pack: String::new(), media: Some(root.to_string()), solstice: PathBuf::new(), results: results.clone(), phases: None, from: None, repeat: 1, isolate: false, keep: false };
        let got = media_in_hand(&o, &pack, &[1]);
        let _ = fs::remove_dir_all(&results);

        let location = got.expect("the medium is in hand").medium("disc").expect("the pack names it").location.clone();
        assert!(Path::new(&location).is_absolute(), "the copy's place is a full path: {location}");
        assert!(location.ends_with("-disc.iso"), "the copy in the cache: {location}");
        assert_eq!(locate(Some(root), &location).expect("it locates"), location);
    }

}
