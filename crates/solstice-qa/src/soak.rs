//! `solstice-soak`: run a pack many times and report what the runs did -- how often each phase
//! passed, what failed and where, and how long each step took to come.
//!
//!     solstice-soak run PACK --runs N [--jobs J] [--isolate] [--media ROOT] [--results DIR]
//!                            [--phases N,N...] [--from DIR] [--solstice BIN] [--keep]
//!     solstice-soak report RUN... [--out DIR]
//!
//! `run` starts `solstice-qa run` (the one beside this program) N times, at most J at once, each
//! run in its own directory under `--results` (default `qa-results`), and keeps in
//! `RESULTS/soak-<release>-<date and time>/` each run's output (`run-K.out`), the runs and their
//! verdicts (`runs.txt`), and the statistics (`stats.txt`, `stats.json`, `stats.html`), written
//! again after every run.  A run keeps its logs and reports, not its disks, pass or fail
//! (`--keep` keeps them).  `--from DIR` names the kept disks a phase that starts from one copies
//! (an earlier run's `kept/`): every run starts from its own fresh copy, so a soak of `--phases 3
//! --from ...` repeats one IPL of one installed machine.  Runs side by side need `--isolate` when the pack gives a station a
//! port of its own.  The media are fetched once, before the first run.  Ctrl-C (SIGINT, or
//! SIGTERM) starts no more runs; the runs going end the way a run ends (`solstice-qa`), and the
//! statistics are written over the runs that ended.
//!
//! `report` gives the same statistics over runs made before: run directories, or directories
//! holding them; `--out` writes the three files there as well.
//!
//! Exit status: 0 every run passed, 1 a run failed, 2 refused.

use solstice_host::fs::Duplicate;
use std::fs::{self, File};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Child, ExitCode, Stdio};
use std::time::{Duration, Instant};

use solstice_qa::{interrupted, say};
use solstice_qa::machine;
use solstice_qa::pack;
use solstice_qa::report::elapsed;
use solstice_qa::stats::{self, RunSummary};
use solstice_system::sys::{self, Civil};

const USAGE: &str = "usage: solstice-soak run PACK --runs N [--jobs J] [--isolate] [--media ROOT] [--results DIR] [--phases N,N...] [--from DIR] [--solstice BIN] [--keep]\n       solstice-soak report RUN... [--out DIR]";
/// The line of `solstice-qa`'s output that names its run's directory.
const RUN_DIR: &str = "solstice-qa: the run's directory is ";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = match args.first().map(String::as_str) {
        Some("run") => soak(&args[1..]),
        Some("report") => report(&args[1..]),
        _ => {
            eprintln!("{USAGE}");
            2
        }
    };
    ExitCode::from(code)
}

struct Options {
    pack: String,
    runs: usize,
    jobs: usize,
    isolate: bool,
    keep: bool,
    media: Option<String>,
    results: PathBuf,
    phases: Option<String>,
    from: Option<PathBuf>,
    solstice: Option<String>,
}

fn options(args: &[String]) -> Result<Options, String> {
    let mut o = Options { pack: String::new(), runs: 0, jobs: 1, isolate: false, keep: false, media: None, results: PathBuf::from("qa-results"), phases: None, from: None, solstice: None };
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let mut value = |what: &str| it.next().cloned().ok_or_else(|| format!("{a}: {what} expected"));
        let count = |s: String, what: &str| s.parse::<usize>().ok().filter(|&n| n >= 1).ok_or_else(|| format!("{a} {s}: {what}, 1 or more"));
        match a.as_str() {
            "--runs" => o.runs = count(value("a number of runs")?, "a number of runs")?,
            "--jobs" => o.jobs = count(value("a number of runs at once")?, "a number of runs at once")?,
            "--isolate" => o.isolate = true,
            "--keep" => o.keep = true,
            "--media" => o.media = Some(value("a directory or a URL")?),
            "--results" => o.results = PathBuf::from(value("a directory")?),
            "--phases" => o.phases = Some(value("N,N...")?),
            "--from" => o.from = Some(PathBuf::from(value("a directory of kept disks")?)),
            "--solstice" => o.solstice = Some(value("the solstice program")?),
            s if s.starts_with('-') => return Err(format!("{s}: no such option")),
            s if o.pack.is_empty() => o.pack = s.to_string(),
            s => return Err(format!("{s}: one pack at a time")),
        }
    }
    if o.pack.is_empty() || o.runs == 0 {
        return Err("name the pack and --runs N".into());
    }
    Ok(o)
}

/// A run under way.
struct Running {
    k: usize,
    child: Child,
    out: PathBuf,
    started: Instant,
}

fn soak(args: &[String]) -> u8 {
    let o = match options(args) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("solstice-soak: {e}\n{USAGE}");
            return 2;
        }
    };
    let pack = match fs::read_to_string(&o.pack).map_err(|e| e.to_string()).and_then(|t| pack::parse(&t).map_err(|e| e.to_string())) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("solstice-soak: {}: {e}", o.pack);
            return 2;
        }
    };
    if o.jobs > 1 && pack.fixed_ports() && !o.isolate {
        eprintln!("solstice-soak: the pack gives a station a port of its own: {} runs at once would all want it -- add --isolate", o.jobs);
        return 2;
    }
    let wanted: Vec<u32> = match &o.phases {
        None => pack.phases.iter().map(|p| p.number).collect(),
        Some(list) => match list.split(',').map(|n| n.trim().parse()).collect() {
            Ok(v) => v,
            Err(_) => {
                eprintln!("solstice-soak: --phases {list}: phase numbers, such as 2,3");
                return 2;
            }
        },
    };
    // A phase that starts from a kept disk: the disk is there before the first run, or no run.
    for phase in pack.phases.iter().filter(|p| wanted.contains(&p.number)) {
        if let Some(name) = &phase.from {
            if wanted.iter().any(|&n| pack.phases.iter().any(|q| q.number == n && q.number < phase.number && q.keep.as_deref() == Some(name.as_str()))) {
                continue; // an earlier phase of the same run keeps it
            }
            match &o.from {
                Some(dir) if dir.join(name).is_dir() => {}
                Some(dir) => {
                    eprintln!("solstice-soak: phase {} starts from the disk kept as {name:?}: {} holds no {name}/", phase.number, dir.display());
                    return 2;
                }
                None => {
                    eprintln!("solstice-soak: phase {} starts from the disk kept as {name:?}: name the directory holding it with --from", phase.number);
                    return 2;
                }
            }
        }
    }
    let qa = std::env::current_exe().ok().and_then(|e| e.parent().map(|d| d.join("solstice-qa"))).filter(|p| p.is_file());
    let Some(qa) = qa else {
        eprintln!("solstice-soak: solstice-qa is not beside this program");
        return 2;
    };
    let stamp = Civil::local(sys::now() as i64).stamp();
    let dir = o.results.join(format!("soak-{}-{stamp}", pack.release));
    if let Err(e) = fs::create_dir_all(&dir) {
        eprintln!("solstice-soak: {}: {e}", dir.display());
        return 2;
    }
    match machine::prefetch(&pack, o.media.as_deref(), &wanted, &o.results) {
        Ok(names) => {
            for n in names {
                say(&format!("solstice-soak: the medium {n} is in the cache"));
            }
        }
        Err(e) => {
            eprintln!("solstice-soak: {e}");
            return 2;
        }
    }
    say(&format!("solstice-soak: {} runs of {}, {} at once{}; the soak's directory is {}", o.runs, o.pack, o.jobs, if o.isolate { ", each isolated" } else { "" }, dir.display()));

    let mut forward: Vec<String> = vec!["run".into(), o.pack.clone(), "--results".into(), o.results.display().to_string()];
    for (flag, v) in [("--media", &o.media), ("--phases", &o.phases), ("--solstice", &o.solstice)] {
        if let Some(v) = v {
            forward.push(flag.into());
            forward.push(v.clone());
        }
    }
    if let Some(dir) = &o.from {
        forward.push("--from".into());
        forward.push(dir.display().to_string());
    }
    for (on, flag) in [(o.isolate, "--isolate"), (o.keep, "--keep")] {
        if on {
            forward.push(flag.into());
        }
    }

    let t0 = Instant::now();
    let mut next = 1;
    let mut running: Vec<Running> = Vec::new();
    let mut runs: Vec<RunSummary> = Vec::new();
    let mut lost = 0usize;
    let mut ledger = String::new();
    sys::install_stop_signals();
    let mut stopping = false;
    while next <= o.runs || !running.is_empty() {
        if let (Some(sig), false) = (interrupted(), stopping) {
            // a Ctrl-C at the terminal reaches the runs too; a signal to this program alone is
            // passed on
            stopping = true;
            next = o.runs + 1;
            say(&format!("solstice-soak: the program was sent {sig}: no more runs begin; the {} going end as runs end", running.len()));
            for r in &running {
                let _ = sys::interrupt(r.child.id() as i32);
            }
        }
        while running.len() < o.jobs && next <= o.runs {
            let out = dir.join(format!("run-{next}.out"));
            let started = File::create(&out).and_then(|f| {
                let err = f.duplicate()?;
                solstice_host::process::program(&qa).args(&forward).stdin(Stdio::null()).stdout(f).stderr(err).spawn()
            });
            match started {
                Ok(child) => running.push(Running { k: next, child, out, started: Instant::now() }),
                Err(e) => {
                    eprintln!("solstice-soak: run {next} did not start: {e}");
                    return 2;
                }
            }
            next += 1;
        }
        std::thread::sleep(Duration::from_millis(200));
        let mut i = 0;
        while i < running.len() {
            let status = match running[i].child.try_wait() {
                Ok(Some(s)) => s,
                _ => {
                    i += 1;
                    continue;
                }
            };
            let r = running.remove(i);
            let text = fs::read_to_string(&r.out).unwrap_or_default();
            // the run's lines are stamped: the directory follows the words, wherever they begin
            let run_dir = text.lines().find_map(|l| l.split_once(RUN_DIR).map(|(_, d)| d)).map(PathBuf::from);
            let summary = run_dir.as_deref().map(stats::read_run);
            let line = match summary {
                Some(Ok(s)) => {
                    let what = if s.verdict == "PASS" {
                        "PASS".to_string()
                    } else {
                        stats::compute(std::slice::from_ref(&s)).failures.first().map_or("FAIL".to_string(), |g| format!("FAIL {}", g.signature))
                    };
                    let line = format!("run {}/{}: {what} ({}) {}", r.k, o.runs, elapsed(r.started.elapsed()), s.dir.display());
                    runs.push(s);
                    line
                }
                Some(Err(e)) => {
                    lost += 1;
                    format!("run {}/{}: no summary ({e}); see {}", r.k, o.runs, r.out.display())
                }
                None => {
                    lost += 1;
                    format!("run {}/{}: ended {status} before it named its directory; see {}", r.k, o.runs, r.out.display())
                }
            };
            say(&line);
            ledger.push_str(&line);
            ledger.push('\n');
            let _ = fs::write(dir.join("runs.txt"), &ledger);
            write_stats(&dir, &runs);
        }
    }
    let s = stats::compute(&runs);
    say(&format!("\n{}", s.text().trim_end()));
    if lost > 0 {
        say(&format!("\n{lost} run(s) left no summary: see runs.txt"));
    }
    let passed = s.passed == s.runs && s.runs == o.runs && lost == 0;
    say(&format!("\nsolstice-soak: {} in {} -- {}", if passed { "PASS" } else { "FAIL" }, elapsed(t0.elapsed()), dir.join("stats.html").display()));
    if passed {
        0
    } else {
        1
    }
}

fn write_stats(dir: &Path, runs: &[RunSummary]) {
    let s = stats::compute(runs);
    let _ = fs::write(dir.join("stats.txt"), s.text());
    let _ = fs::write(dir.join("stats.json"), s.json().dump_pretty(1) + "\n");
    if let Ok(mut f) = File::create(dir.join("stats.html")) {
        let _ = f.write_all(s.html().as_bytes());
    }
}

fn report(args: &[String]) -> u8 {
    let mut out: Option<PathBuf> = None;
    let mut paths: Vec<PathBuf> = Vec::new();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--out" => match it.next() {
                Some(d) => out = Some(PathBuf::from(d)),
                None => {
                    eprintln!("solstice-soak: --out: a directory expected");
                    return 2;
                }
            },
            s if s.starts_with('-') => {
                eprintln!("solstice-soak: {s}: no such option\n{USAGE}");
                return 2;
            }
            s => paths.push(PathBuf::from(s)),
        }
    }
    let dirs = stats::find_runs(&paths);
    if dirs.is_empty() {
        eprintln!("solstice-soak: no run (a directory holding summary.json) under {}", paths.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join(", "));
        return 2;
    }
    let mut runs = Vec::new();
    for d in dirs {
        match stats::read_run(&d) {
            Ok(r) => runs.push(r),
            Err(e) => eprintln!("solstice-soak: skipped: {e}"),
        }
    }
    let s = stats::compute(&runs);
    say(s.text().trim_end());
    if let Some(dir) = out {
        if let Err(e) = fs::create_dir_all(&dir) {
            eprintln!("solstice-soak: {}: {e}", dir.display());
            return 2;
        }
        write_stats(&dir, &runs);
        say(&format!("\nsolstice-soak: {}", dir.join("stats.html").display()));
    }
    if s.passed == s.runs {
        0
    } else {
        1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn from_names_the_kept_disks_every_run_copies() {
        let o = options(&args(&["p.pack", "--runs", "50", "--jobs", "10", "--phases", "3", "--from", "qa-results/X/kept"])).unwrap();
        assert_eq!((o.runs, o.jobs, o.phases.as_deref()), (50, 10, Some("3")));
        assert_eq!(o.from, Some(PathBuf::from("qa-results/X/kept")));
        assert_eq!(options(&args(&["p.pack", "--runs", "1"])).unwrap().from, None);
        assert_eq!(options(&args(&["p.pack", "--runs", "1", "--from"])).err().as_deref(), Some("--from: a directory of kept disks expected"));
    }
}
