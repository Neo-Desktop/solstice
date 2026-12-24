//! Statistics over many runs of a pack: how often each phase passed, what failed and where, and
//! how long each step took to come -- in wall seconds since the phase's boot, in seconds since
//! the step before it, and in the instructions the machine had run.
//!
//! The input is each run's `summary.json` ([`crate::report`]); the output is a text table, a
//! JSON document and an HTML page.  A step is the same step across runs when its phase, its
//! place in the phase and its goal agree.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use solstice_formats::json::{self, Object, Value};

use crate::engine::FailKind;
use crate::report::{esc, millions, CSS};

/// One run, as its `summary.json` gives it.
#[derive(Clone, Debug, PartialEq)]
pub struct RunSummary {
    pub dir: PathBuf,
    pub pack: String,
    pub verdict: String,
    pub phases: Vec<PhaseSummary>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PhaseSummary {
    pub phase: u64,
    pub title: String,
    pub verdict: String,
    pub wall_s: Option<f64>,
    pub exit: Option<String>,
    pub failure_kind: Option<String>,
    pub failure_line: Option<u64>,
    pub failed_step: Option<u64>,
    pub refused: Option<String>,
    pub steps: Vec<StepSummary>,
    /// The failure as text, until the structured fields are filled from it.
    failure_text: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct StepSummary {
    pub goal: String,
    pub line: u64,
    pub reached_s: Option<f64>,
    pub reached_step: Option<u64>,
}

/// Read `DIR/summary.json`.
pub fn read_run(dir: &Path) -> Result<RunSummary, String> {
    let path = dir.join("summary.json");
    let text = std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let v = json::parse(&text).map_err(|e| format!("{}: {e:?}", path.display()))?;
    let s = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).map(str::to_string);
    let u = |v: &Value, k: &str| v.get(k).and_then(Value::as_i64).map(|n| n.max(0) as u64);
    let f = |v: &Value, k: &str| v.get(k).and_then(Value::as_f64);
    let phases = v
        .get("phases")
        .and_then(Value::as_array)
        .unwrap_or(&[])
        .iter()
        .map(|p| PhaseSummary {
            phase: u(p, "phase").unwrap_or(0),
            title: s(p, "title").unwrap_or_default(),
            verdict: s(p, "verdict").unwrap_or_default(),
            wall_s: f(p, "wall_s"),
            exit: s(p, "exit"),
            failure_kind: s(p, "failure_kind"),
            failure_line: u(p, "failure_line"),
            failed_step: u(p, "failed_step"),
            refused: s(p, "refused"),
            failure_text: s(p, "failure"),
            steps: p
                .get("steps")
                .and_then(Value::as_array)
                .unwrap_or(&[])
                .iter()
                .map(|st| StepSummary {
                    goal: s(st, "goal").unwrap_or_default(),
                    line: u(st, "line").unwrap_or(0),
                    reached_s: f(st, "reached_s"),
                    reached_step: u(st, "reached_step"),
                })
                .collect(),
        })
        .collect();
    let mut phases: Vec<PhaseSummary> = phases;
    for p in &mut phases {
        // a summary written before the structured fields: the failure's text has them
        if let (Some(text), None) = (p.failure_text.take(), &p.failure_kind) {
            if let Some((kind, rest)) = text.split_once(" at pack line ") {
                p.failure_kind = Some(kind.to_string());
                p.failure_line = rest.split(':').next().and_then(|n| n.trim().parse().ok());
            }
            if p.failed_step.is_none() {
                p.failed_step = p.steps.iter().position(|st| st.reached_s.is_none()).map(|i| i as u64);
            }
        }
    }
    Ok(RunSummary { dir: dir.to_path_buf(), pack: s(&v, "pack").unwrap_or_default(), verdict: s(&v, "verdict").unwrap_or_default(), phases })
}

/// The run directories under `paths`: a directory holding `summary.json` is a run; any other
/// is searched one level down.  In name order.
pub fn find_runs(paths: &[PathBuf]) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for p in paths {
        if p.join("summary.json").is_file() {
            out.push(p.clone());
        } else if let Ok(entries) = std::fs::read_dir(p) {
            let mut found: Vec<PathBuf> = entries.flatten().map(|e| e.path()).filter(|d| d.join("summary.json").is_file()).collect();
            found.sort();
            out.extend(found);
        }
    }
    out
}

/// A set of numbers in brief.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Spread {
    pub n: usize,
    pub min: f64,
    pub p50: f64,
    pub mean: f64,
    pub p90: f64,
    pub max: f64,
    /// The sample standard deviation (0 for one value).
    pub sd: f64,
}

pub fn spread(values: &[f64]) -> Option<Spread> {
    if values.is_empty() {
        return None;
    }
    let mut v = values.to_vec();
    v.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let n = v.len();
    let mean = v.iter().sum::<f64>() / n as f64;
    let p50 = if n % 2 == 1 { v[n / 2] } else { (v[n / 2 - 1] + v[n / 2]) / 2.0 };
    let rank = ((0.9 * n as f64).ceil() as usize).clamp(1, n);
    let sd = if n > 1 { (v.iter().map(|x| (x - mean).powi(2)).sum::<f64>() / (n - 1) as f64).sqrt() } else { 0.0 };
    Some(Spread { n, min: v[0], p50, mean, p90: v[rank - 1], max: v[n - 1], sd })
}

/// The Wilson score interval of `k` successes in `n`, at 95 %.
pub fn wilson(k: usize, n: usize) -> (f64, f64) {
    if n == 0 {
        return (0.0, 1.0);
    }
    let (z, n_f) = (1.96f64, n as f64);
    let p = k as f64 / n_f;
    let denom = 1.0 + z * z / n_f;
    let centre = (p + z * z / (2.0 * n_f)) / denom;
    let margin = z * (p * (1.0 - p) / n_f + z * z / (4.0 * n_f * n_f)).sqrt() / denom;
    ((centre - margin).max(0.0), (centre + margin).min(1.0))
}

/// The failures that look alike, and the runs they happened in.
#[derive(Clone, Debug, PartialEq)]
pub struct FailureGroup {
    pub signature: String,
    pub runs: Vec<PathBuf>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct StepStats {
    /// 1-based, in its phase.
    pub index: usize,
    pub goal: String,
    pub line: u64,
    /// Runs that reached the phase, and of them the runs that reached this step.
    pub attempted: usize,
    pub reached: usize,
    /// Wall seconds since the phase's boot.
    pub at_s: Option<Spread>,
    /// Wall seconds since the step before it (since the boot, for the first).
    pub since_prev_s: Option<Spread>,
    /// The instructions the machine had run, the IPL counting from zero.
    pub at_step: Option<Spread>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PhaseStats {
    pub phase: u64,
    pub title: String,
    pub attempted: usize,
    pub passed: usize,
    /// Wall seconds of the phases that passed.
    pub wall_s: Option<Spread>,
    pub steps: Vec<StepStats>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Stats {
    pub pack: String,
    pub runs: usize,
    pub passed: usize,
    pub interval: (f64, f64),
    pub failures: Vec<FailureGroup>,
    pub phases: Vec<PhaseStats>,
}

/// What a failed phase's failure looks like, the parts that vary from run to run left out.
fn signature(p: &PhaseSummary) -> String {
    if let Some(why) = &p.refused {
        return format!("phase {}: REFUSED: {why}", p.phase);
    }
    // an expectation that did not hold ended nothing: its line is where it is
    let waited = if p.failure_kind.as_deref() == Some(FailKind::Expect.name()) {
        String::new()
    } else {
        p.failed_step.and_then(|i| p.steps.get(i as usize).map(|s| (i, s))).map_or_else(
            || ", at the phase's end".to_string(),
            |(i, s)| format!(", waiting for step {} {}", i + 1, s.goal),
        )
    };
    format!(
        "phase {}: {} at pack line {}{waited}{}",
        p.phase,
        p.failure_kind.as_deref().unwrap_or("FAIL"),
        p.failure_line.map_or("?".to_string(), |l| l.to_string()),
        p.exit.as_deref().map_or(String::new(), |e| format!(", the run ended {e}"))
    )
}

pub fn compute(runs: &[RunSummary]) -> Stats {
    let passed = runs.iter().filter(|r| r.verdict == "PASS").count();
    let mut groups: BTreeMap<String, Vec<PathBuf>> = BTreeMap::new();
    for r in runs.iter().filter(|r| r.verdict != "PASS") {
        let sig = r.phases.iter().find(|p| p.verdict == "FAIL").map_or_else(|| "no phase failed, and the run did not pass".to_string(), signature);
        groups.entry(sig).or_default().push(r.dir.clone());
    }
    let mut failures: Vec<FailureGroup> = groups.into_iter().map(|(signature, runs)| FailureGroup { signature, runs }).collect();
    failures.sort_by(|a, b| b.runs.len().cmp(&a.runs.len()).then(a.signature.cmp(&b.signature)));

    // phases and steps, in the order the runs give them
    let mut phase_order: Vec<(u64, String)> = Vec::new();
    for r in runs {
        for p in &r.phases {
            if !phase_order.iter().any(|(n, _)| *n == p.phase) {
                phase_order.push((p.phase, p.title.clone()));
            }
        }
    }
    let phases = phase_order
        .into_iter()
        .map(|(number, title)| {
            let ran: Vec<&PhaseSummary> = runs.iter().filter_map(|r| r.phases.iter().find(|p| p.phase == number && p.verdict != "NOT RUN")).collect();
            let passes: Vec<f64> = ran.iter().filter(|p| p.verdict == "PASS").filter_map(|p| p.wall_s).collect();
            let longest = ran.iter().map(|p| p.steps.len()).max().unwrap_or(0);
            let steps = (0..longest)
                .map(|i| {
                    let with: Vec<&PhaseSummary> = ran.iter().copied().filter(|p| p.steps.len() > i).collect();
                    let goal = with.first().map(|p| p.steps[i].goal.clone()).unwrap_or_default();
                    let line = with.first().map_or(0, |p| p.steps[i].line);
                    let same: Vec<&PhaseSummary> = with.into_iter().filter(|p| p.steps[i].goal == goal).collect();
                    let at: Vec<f64> = same.iter().filter_map(|p| p.steps[i].reached_s).collect();
                    let since: Vec<f64> = same
                        .iter()
                        .filter_map(|p| {
                            let now = p.steps[i].reached_s?;
                            let before = if i == 0 { Some(0.0) } else { p.steps[i - 1].reached_s };
                            before.map(|b| now - b)
                        })
                        .collect();
                    let instr: Vec<f64> = same.iter().filter_map(|p| p.steps[i].reached_s.and(p.steps[i].reached_step).map(|s| s as f64)).collect();
                    StepStats {
                        index: i + 1,
                        goal,
                        line,
                        attempted: same.len(),
                        reached: at.len(),
                        at_s: spread(&at),
                        since_prev_s: spread(&since),
                        at_step: spread(&instr),
                    }
                })
                .collect();
            PhaseStats {
                phase: number,
                title,
                attempted: ran.len(),
                passed: ran.iter().filter(|p| p.verdict == "PASS").count(),
                wall_s: spread(&passes),
                steps,
            }
        })
        .collect();
    Stats { pack: runs.first().map(|r| r.pack.clone()).unwrap_or_default(), runs: runs.len(), passed, interval: wilson(passed, runs.len()), failures, phases }
}

fn secs(s: &Option<Spread>) -> String {
    s.map_or("--".to_string(), |s| format!("{:.1} [{:.1}-{:.1}] sd {:.2}", s.p50, s.min, s.max, s.sd))
}

fn instr(s: &Option<Spread>) -> String {
    s.map_or("--".to_string(), |s| {
        if s.sd == 0.0 {
            format!("{} (every run)", millions(s.p50 as u64))
        } else {
            format!("{} [{} - {}] sd {}", millions(s.p50 as u64), millions(s.min as u64), millions(s.max as u64), millions(s.sd as u64))
        }
    })
}

impl Stats {
    pub fn headline(&self) -> String {
        format!(
            "{} -- {} run(s): {} PASS, {} FAIL ({:.1} % passed; 95 % interval {:.1}-{:.1} %)",
            self.pack,
            self.runs,
            self.passed,
            self.runs - self.passed,
            if self.runs == 0 { 0.0 } else { 100.0 * self.passed as f64 / self.runs as f64 },
            100.0 * self.interval.0,
            100.0 * self.interval.1
        )
    }

    pub fn text(&self) -> String {
        let mut t = format!("{}\n", self.headline());
        if !self.failures.is_empty() {
            t.push_str("\nfailures\n");
            for g in &self.failures {
                let _ = writeln!(t, "  {:>4}  {}", g.runs.len(), g.signature);
                for d in &g.runs {
                    let _ = writeln!(t, "          {}", d.display());
                }
            }
        }
        for p in &self.phases {
            let _ = writeln!(
                t,
                "\nphase {} {:?}: {} of {} passed; wall of the passes median {}",
                p.phase,
                p.title,
                p.passed,
                p.attempted,
                secs(&p.wall_s)
            );
            let _ = writeln!(t, "  {:<4} {:<48} {:>7}  {:<30} {:<30} instructions, median [min - max]", "step", "goal", "reached", "at (s), median [min-max]", "since the step before (s)");
            for s in &p.steps {
                let goal: String = s.goal.chars().take(48).collect();
                let _ = writeln!(t, "  {:<4} {:<48} {:>3}/{:<3}  {:<30} {:<30} {}", s.index, goal, s.reached, s.attempted, secs(&s.at_s), secs(&s.since_prev_s), instr(&s.at_step));
            }
        }
        t
    }

    pub fn json(&self) -> Value {
        let sp = |s: &Option<Spread>| -> Value {
            s.map_or(Value::Null, |s| {
                let mut o = Object::new();
                o.set("n", s.n as u64);
                o.set("min", s.min);
                o.set("p50", s.p50);
                o.set("mean", s.mean);
                o.set("p90", s.p90);
                o.set("max", s.max);
                o.set("sd", s.sd);
                Value::Object(o)
            })
        };
        let mut o = Object::new();
        o.set("pack", self.pack.as_str());
        o.set("runs", self.runs as u64);
        o.set("passed", self.passed as u64);
        o.set("pass_interval_95", vec![self.interval.0, self.interval.1]);
        let failures: Vec<Value> = self
            .failures
            .iter()
            .map(|g| {
                let mut f = Object::new();
                f.set("signature", g.signature.as_str());
                f.set("count", g.runs.len() as u64);
                f.set("runs", g.runs.iter().map(|d| d.display().to_string()).collect::<Vec<_>>());
                Value::Object(f)
            })
            .collect();
        o.set("failures", failures);
        let phases: Vec<Value> = self
            .phases
            .iter()
            .map(|p| {
                let mut q = Object::new();
                q.set("phase", p.phase);
                q.set("title", p.title.as_str());
                q.set("attempted", p.attempted as u64);
                q.set("passed", p.passed as u64);
                q.set("wall_s", sp(&p.wall_s));
                let steps: Vec<Value> = p
                    .steps
                    .iter()
                    .map(|s| {
                        let mut r = Object::new();
                        r.set("step", s.index as u64);
                        r.set("goal", s.goal.as_str());
                        r.set("line", s.line);
                        r.set("attempted", s.attempted as u64);
                        r.set("reached", s.reached as u64);
                        r.set("at_s", sp(&s.at_s));
                        r.set("since_prev_s", sp(&s.since_prev_s));
                        r.set("at_instructions", sp(&s.at_step));
                        Value::Object(r)
                    })
                    .collect();
                q.set("steps", steps);
                Value::Object(q)
            })
            .collect();
        o.set("phases", phases);
        Value::Object(o)
    }

    pub fn html(&self) -> String {
        let verdict = if self.passed == self.runs { "pass" } else { "fail" };
        let mut h = format!(
            "<!doctype html>\n<html lang=\"en\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\
             <title>{} statistics</title><style>{CSS}</style></head><body>\n<header><h1>{} <span class=\"v {verdict}\">{}/{}</span></h1><p>{}</p></header>\n",
            esc(&self.pack),
            esc(&self.pack),
            self.passed,
            self.runs,
            esc(&self.headline())
        );
        if !self.failures.is_empty() {
            h.push_str("<h2>Failures</h2><table><tr><th>runs</th><th>what failed</th></tr>\n");
            for g in &self.failures {
                let runs: Vec<String> = g
                    .runs
                    .iter()
                    .map(|d| {
                        let name = d.file_name().map_or(String::new(), |n| n.to_string_lossy().to_string());
                        format!("<a href=\"{}/report.html\">{}</a>", esc(&d.display().to_string()), esc(&name))
                    })
                    .collect();
                let _ = writeln!(h, "<tr><td>{}</td><td class=\"why\">{}<br><small>{}</small></td></tr>", g.runs.len(), esc(&g.signature), runs.join(" · "));
            }
            h.push_str("</table>\n");
        }
        for p in &self.phases {
            let _ = writeln!(
                h,
                "<h2>Phase {} {}</h2><p>{} of {} passed; wall of the passes: median {}</p>",
                p.phase,
                esc(&p.title),
                p.passed,
                p.attempted,
                esc(&secs(&p.wall_s))
            );
            h.push_str("<table><tr><th>step</th><th>goal</th><th>reached</th><th>at (s)</th><th>since the step before (s)</th><th>instructions</th></tr>\n");
            for s in &p.steps {
                let _ = writeln!(
                    h,
                    "<tr><td>{}</td><td><code>{}</code> <small>line {}</small></td><td>{}/{}</td><td>{}</td><td>{}</td><td>{}</td></tr>",
                    s.index,
                    esc(&s.goal),
                    s.line,
                    s.reached,
                    s.attempted,
                    esc(&secs(&s.at_s)),
                    esc(&secs(&s.since_prev_s)),
                    esc(&instr(&s.at_step))
                );
            }
            h.push_str("</table>\n");
        }
        h.push_str("<p><small>at: wall seconds since the phase's boot, median [min-max] and standard deviation; instructions: the count the machine had reached, each IPL counting from zero.</small></p></body></html>\n");
        h
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(dir: &str, verdict: &str, steps: &[(f64, u64)], fail: Option<(&str, u64, u64, &str)>) -> RunSummary {
        let mut st: Vec<StepSummary> = steps.iter().map(|&(s, i)| StepSummary { goal: "\"g\"".into(), line: 5, reached_s: Some(s), reached_step: Some(i) }).collect();
        st.push(StepSummary { goal: "ipl 2".into(), line: 9, reached_s: None, reached_step: None });
        if verdict == "PASS" {
            st.last_mut().unwrap().reached_s = Some(40.0);
            st.last_mut().unwrap().reached_step = Some(0);
        }
        RunSummary {
            dir: PathBuf::from(dir),
            pack: "p.pack".into(),
            verdict: verdict.into(),
            phases: vec![PhaseSummary {
                phase: 1,
                title: "one".into(),
                verdict: verdict.into(),
                wall_s: Some(if verdict == "PASS" { 40.0 } else { 3.0 }),
                exit: fail.map(|f| f.3.to_string()),
                failure_kind: fail.map(|f| f.0.to_string()),
                failure_line: fail.map(|f| f.1),
                failed_step: fail.map(|f| f.2),
                refused: None,
                steps: st,
                failure_text: None,
            }],
        }
    }

    #[test]
    fn a_spread_has_its_median_percentile_and_deviation() {
        let s = spread(&[3.0, 1.0, 2.0, 4.0]).unwrap();
        assert_eq!((s.n, s.min, s.p50, s.max, s.p90), (4, 1.0, 2.5, 4.0, 4.0));
        assert!((s.sd - 1.2910).abs() < 1e-3, "{}", s.sd);
        assert_eq!(spread(&[]), None);
        assert_eq!(spread(&[7.0]).unwrap().sd, 0.0);
    }

    #[test]
    fn the_wilson_interval_brackets_the_rate() {
        let (lo, hi) = wilson(39, 40);
        assert!(lo > 0.86 && lo < 0.88 && hi > 0.99 && hi <= 1.0, "{lo} {hi}");
        assert_eq!(wilson(0, 0), (0.0, 1.0));
    }

    #[test]
    fn failures_that_look_alike_are_counted_together_and_steps_are_spread() {
        let runs = vec![
            run("a", "PASS", &[(2.0, 100), (3.0, 150)], None),
            run("b", "FAIL", &[(2.2, 100)], Some(("STOPPED", 38, 1, "GUEST (exit 4)"))),
            run("c", "PASS", &[(2.4, 100), (3.6, 160)], None),
            run("d", "FAIL", &[(2.0, 100)], Some(("STOPPED", 38, 1, "GUEST (exit 4)"))),
        ];
        let s = compute(&runs);
        assert_eq!((s.runs, s.passed), (4, 2));
        assert_eq!(s.failures.len(), 1);
        assert_eq!(s.failures[0].runs, vec![PathBuf::from("b"), PathBuf::from("d")]);
        assert!(s.failures[0].signature.contains("STOPPED at pack line 38, waiting for step 2"), "{}", s.failures[0].signature);
        let p = &s.phases[0];
        assert_eq!((p.attempted, p.passed), (4, 2));
        assert_eq!(p.steps[0].at_step.unwrap().sd, 0.0, "every run reached step 1 at the same instruction");
        assert_eq!((p.steps[1].reached, p.steps[1].attempted), (2, 2), "the failed runs never had a step 2: {:?}", p.steps[1]);
        let since = p.steps[1].since_prev_s.unwrap();
        assert!((since.min - 1.0).abs() < 1e-9 && (since.max - 1.2).abs() < 1e-9, "{since:?}");
        assert!(s.text().contains("2 run(s)") || s.text().contains("4 run(s)"));
        assert!(s.html().contains("Failures"));
    }
}
