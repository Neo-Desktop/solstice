//! What a run of a pack did, written for a person and for the tools around them: `summary.json`,
//! `junit.xml`, `report.html` in the run's directory, and one line of `history.jsonl` in the
//! directory that holds every run.
//!
//! A report names each medium by the pack's name and location, never the media root, which may
//! be an address the operator keeps to themself.

use std::fmt::Write as _;
use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::path::Path;
use std::time::Duration;

use solstice_formats::json::{Object, Value};

use crate::engine::{self, Expectation, Outcome, Reached};

/// One phase of the run: what the pack asked and what came of it (`None`: not run).
pub struct PhaseReport {
    pub number: u32,
    pub title: String,
    pub outcome: Option<Outcome>,
    /// Why the phase was not run, or could not begin.
    pub refused: Option<String>,
    /// The name the phase's disk was kept under.
    pub kept: Option<String>,
    /// Why the disk the phase was to keep could not be kept: the phase fails, since a later
    /// phase that starts from that disk would fail far from the cause.
    pub keep_failed: Option<String>,
    /// The phase left its run going for the next.
    pub goes_on: bool,
    /// The phase ended with the machine standing by (the system's power-down), the run going.
    pub standby: bool,
}

impl PhaseReport {
    /// How the run ended for this phase, in words: its exit, or standby.
    pub fn ended(&self) -> Option<String> {
        self.outcome.as_ref().and_then(|o| o.exit.map(|e| e.to_string())).or_else(|| self.standby.then(|| "STANDBY".to_string()))
    }
}

impl PhaseReport {
    pub fn verdict(&self) -> &'static str {
        match (&self.outcome, &self.refused) {
            (_, Some(_)) => "FAIL",
            (Some(o), None) if o.passed() && self.keep_failed.is_none() => "PASS",
            (Some(_), None) => "FAIL",
            (None, None) => "NOT RUN",
        }
    }

    /// Why the phase failed, in one line: its refusal, the failure that ended it, or else the
    /// first expectation that did not hold (and how many more did not), or else the disk that
    /// could not be kept.
    pub fn why(&self) -> Option<String> {
        if let Some(r) = &self.refused {
            return Some(r.clone());
        }
        let o = self.outcome.as_ref()?;
        let Some(first) = o.headline() else {
            return self.keep_failed.clone();
        };
        let more = o.unmet().filter(|f| !std::ptr::eq(*f, first)).count();
        Some(match more {
            0 => first.to_string(),
            1 => format!("{first}; and 1 expectation more did not hold"),
            n => format!("{first}; and {n} expectations more did not hold"),
        })
    }
}

/// An expectation in words, for a list: its line, and what it found.
fn expectation_line(e: &Expectation) -> String {
    match e.unmet() {
        None => format!("line {}: {}", e.line(), e.finding()),
        Some(_) => format!("line {}: EXPECT FAILED: {}", e.line(), e.finding()),
    }
}

pub struct RunReport {
    pub pack: String,
    pub release: String,
    pub started: String,
    pub solstice: String,
    pub media: Vec<(String, String)>,
    pub phases: Vec<PhaseReport>,
}

impl RunReport {
    /// Every phase that was asked for passed.
    pub fn passed(&self) -> bool {
        self.phases.iter().all(|p| p.verdict() == "PASS")
    }

    pub fn verdict(&self) -> &'static str {
        if self.passed() {
            "PASS"
        } else {
            "FAIL"
        }
    }

    /// Write the three files into `dir` and a line into `root`'s history.
    pub fn write(&self, dir: &Path, root: &Path) -> std::io::Result<()> {
        fs::write(dir.join("summary.json"), self.summary().dump_pretty(1) + "\n")?;
        fs::write(dir.join("junit.xml"), self.junit())?;
        fs::write(dir.join("report.html"), self.html())?;
        let mut line = self.summary();
        if let Value::Object(o) = &mut line {
            o.set("dir", dir.file_name().map_or(String::new(), |n| n.to_string_lossy().to_string()));
        }
        let mut h = OpenOptions::new().create(true).append(true).open(root.join("history.jsonl"))?;
        writeln!(h, "{}", line.dump())
    }

    pub fn summary(&self) -> Value {
        let mut o = Object::new();
        o.set("pack", self.pack.as_str());
        o.set("release", self.release.as_str());
        o.set("started", self.started.as_str());
        o.set("solstice", self.solstice.as_str());
        o.set("verdict", self.verdict());
        let phases: Vec<Value> = self
            .phases
            .iter()
            .map(|p| {
                let mut q = Object::new();
                q.set("phase", p.number as u64);
                q.set("title", p.title.as_str());
                q.set("verdict", p.verdict());
                q.set("refused", p.refused.clone());
                q.set("kept", p.kept.clone());
                q.set("keep_failed", p.keep_failed.clone());
                q.set("goes_on", p.goes_on);
                if let Some(o) = &p.outcome {
                    q.set("wall_s", o.wall.as_secs_f64());
                    q.set("last_step", o.last_step);
                    q.set("exit", p.ended());
                    // what stopped the run, in the stop's own words: its STOP record's text
                    q.set("stop", o.stop.clone());
                    q.set("completed", o.completed());
                    // what the summary leads with: the failure that ended the phase, or else its
                    // first expectation that did not hold
                    q.set("failure", p.why());
                    q.set("failure_kind", o.headline().map(|f| f.kind.name()));
                    q.set("failure_line", o.headline().map(|f| f.line as u64));
                    // the step that was waited for when the phase ended short (0-based), if one was
                    q.set("failed_step", o.failure.as_ref().and_then(|_| o.steps.iter().position(|s| s.reached.is_none())).map(|i| i as u64));
                    let expectations: Vec<Value> = o
                        .expectations
                        .iter()
                        .map(|e| {
                            let mut r = Object::new();
                            r.set("step", e.step.map(|i| i as u64));
                            r.set("line", e.line() as u64);
                            r.set("met", e.unmet().is_none());
                            r.set("finding", e.finding());
                            Value::Object(r)
                        })
                        .collect();
                    q.set("expectations", expectations);
                    let steps: Vec<Value> = o
                        .steps
                        .iter()
                        .enumerate()
                        .map(|(i, s)| {
                            let mut r = Object::new();
                            r.set("goal", s.goal.as_str());
                            r.set("line", s.line as u64);
                            r.set("reached_s", s.reached.map(|x| x.wall.as_secs_f64()));
                            r.set("reached_step", s.reached.map(|x| x.step));
                            // since the step before (or the phase's start): the wall time, and the
                            // instructions when the count did not start again with an IPL
                            if let Some(x) = s.reached {
                                let before = i.checked_sub(1).and_then(|j| o.steps[j].reached).unwrap_or(Reached { wall: Duration::ZERO, step: 0 });
                                r.set("since_s", x.wall.saturating_sub(before.wall).as_secs_f64());
                                r.set("since_step", x.step.checked_sub(before.step));
                            }
                            Value::Object(r)
                        })
                        .collect();
                    q.set("steps", steps);
                }
                Value::Object(q)
            })
            .collect();
        o.set("phases", phases);
        Value::Object(o)
    }

    pub fn junit(&self) -> String {
        let run: Vec<&PhaseReport> = self.phases.iter().collect();
        let failures = run.iter().filter(|p| p.verdict() == "FAIL").count();
        let skipped = run.iter().filter(|p| p.verdict() == "NOT RUN").count();
        let total: f64 = run.iter().filter_map(|p| p.outcome.as_ref()).map(|o| o.wall.as_secs_f64()).sum();
        let mut x = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
        let _ = writeln!(
            x,
            "<testsuite name=\"{}\" tests=\"{}\" failures=\"{failures}\" skipped=\"{skipped}\" time=\"{total:.1}\">",
            esc(&self.pack),
            run.len()
        );
        for p in run {
            let time = p.outcome.as_ref().map_or(0.0, |o| o.wall.as_secs_f64());
            let _ = write!(x, "  <testcase classname=\"{}\" name=\"phase {} {}\" time=\"{time:.1}\"", esc(&self.release), p.number, esc(&p.title));
            match (p.verdict(), &p.outcome, &p.refused) {
                ("PASS", ..) => x.push_str("/>\n"),
                ("NOT RUN", ..) => x.push_str("><skipped/></testcase>\n"),
                (_, _, Some(why)) => {
                    let _ = writeln!(x, "><failure message=\"{}\"/></testcase>", esc(why));
                }
                (_, Some(o), None) => {
                    // each failure, the one that ended the phase first, with its screen
                    let body: Vec<String> = o.failure.iter().chain(o.unmet()).map(|f| format!("{f}\n{}", f.screen.join("\n"))).collect();
                    let _ = writeln!(x, "><failure message=\"{}\">{}</failure></testcase>", esc(&p.why().unwrap_or_default()), esc(&body.join("\n\n")));
                }
                _ => x.push_str("/>\n"),
            }
        }
        x.push_str("</testsuite>\n");
        x
    }

    pub fn html(&self) -> String {
        let mut h = String::new();
        let _ = write!(
            h,
            "<!doctype html>\n<html lang=\"en\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\
             <title>{} {}</title><style>{CSS}</style></head><body>\n",
            esc(&self.release),
            self.verdict()
        );
        let _ = writeln!(
            h,
            "<header><h1>{} <span class=\"v {}\">{}</span></h1><p>{} · started {} · {}</p></header>",
            esc(&self.release),
            self.verdict().to_lowercase(),
            self.verdict(),
            esc(&self.pack),
            esc(&self.started),
            esc(&self.solstice)
        );
        h.push_str("<table><tr><th>phase</th><th></th><th>verdict</th><th>wall</th><th>instructions</th><th>ended</th></tr>\n");
        for p in &self.phases {
            let o = p.outcome.as_ref();
            let _ = writeln!(
                h,
                "<tr><td><a href=\"#p{n}\">{n}</a></td><td>{}</td><td class=\"v {}\">{}</td><td>{}</td><td>{}</td><td>{}</td></tr>",
                esc(&p.title),
                p.verdict().to_lowercase().replace(' ', "-"),
                p.verdict(),
                o.map_or(String::new(), |o| elapsed(o.wall)),
                o.map_or(String::new(), |o| millions(o.last_step)),
                if p.goes_on { "goes on".to_string() } else { p.ended().map_or(String::new(), |e| esc(&e)) },
                n = p.number
            );
        }
        h.push_str("</table>\n");
        for p in &self.phases {
            let _ = writeln!(h, "<section id=\"p{}\"><h2>Phase {} {} <span class=\"v {}\">{}</span></h2>", p.number, p.number, esc(&p.title), p.verdict().to_lowercase().replace(' ', "-"), p.verdict());
            if let Some(why) = &p.refused {
                let _ = writeln!(h, "<p class=\"why\">{}</p>", esc(why));
            }
            let Some(o) = &p.outcome else {
                h.push_str("</section>\n");
                continue;
            };
            if let Some(stop) = &o.stop {
                let _ = writeln!(h, "<p>The run's stop: <code>{}</code></p>", esc(stop));
            }
            for f in o.failure.iter().chain(o.unmet()) {
                let _ = writeln!(h, "<p class=\"why\">{}</p><pre class=\"screen\">{}</pre>", esc(&f.to_string()), esc(&f.screen.join("\n")));
            }
            h.push_str("<table><tr><th>step</th><th>goal</th><th>reached</th><th>instructions</th><th>since the step before</th><th>rules answered, expectations</th></tr>\n");
            for (i, s) in o.steps.iter().enumerate() {
                let mut rules: Vec<String> = s.rules.iter().map(|(l, m, n)| format!("{} ×{n} (line {l})", esc(m))).collect();
                rules.extend(o.expectations.iter().filter(|e| e.step == Some(i)).map(|e| esc(&expectation_line(e))));
                let before = i.checked_sub(1).and_then(|j| o.steps[j].reached).unwrap_or(Reached { wall: Duration::ZERO, step: 0 });
                let _ = writeln!(
                    h,
                    "<tr><td>{}</td><td><code>{}</code> <small>line {}</small></td><td>{}</td><td>{}</td><td>{}</td><td>{}</td></tr>",
                    i + 1,
                    esc(&s.goal),
                    s.line,
                    s.reached.map_or("—".to_string(), |r| elapsed(r.wall)),
                    s.reached.map_or(String::new(), |r| millions(r.step)),
                    s.reached.map_or(String::new(), |r| engine::since(before, r)),
                    rules.join("<br>")
                );
            }
            h.push_str("</table>\n");
            let at_end: Vec<String> = o.expectations.iter().filter(|e| e.step.is_none()).map(|e| esc(&expectation_line(e))).collect();
            if !at_end.is_empty() {
                let _ = writeln!(h, "<p>While the run's end was waited for: {}</p>", at_end.join("<br>"));
            }
            if !o.srcs.is_empty() {
                let _ = writeln!(h, "<details><summary>{} SRCs</summary><pre>", o.srcs.len());
                for (step, code) in &o.srcs {
                    let _ = writeln!(h, "{:>16}  {}", millions(*step), esc(code));
                }
                h.push_str("</pre></details>\n");
            }
            if let Some(k) = &p.kept {
                let _ = writeln!(h, "<p>The disk was kept as <code>kept/{}</code>.</p>", esc(k));
            }
            if let Some(why) = &p.keep_failed {
                let _ = writeln!(h, "<p class=\"why\">{}</p>", esc(why));
            }
            let _ = writeln!(
                h,
                "<p class=\"logs\"><a href=\"phase-{n}/console.txt\">console transcript</a> · <a href=\"phase-{n}/operator.log\">operator log</a> · \
                 <a href=\"phase-{n}/events.jsonl\">events</a> · <a href=\"phase-{n}/boot.out\">program output</a></p></section>",
                n = p.number
            );
        }
        if !self.media.is_empty() {
            h.push_str("<details><summary>media</summary><pre>");
            for (name, loc) in &self.media {
                let _ = writeln!(h, "{} = {}", esc(name), esc(loc));
            }
            h.push_str("</pre></details>\n");
        }
        h.push_str("</body></html>\n");
        h
    }
}

/// `1h02m03s`, `4m05s`, `9.8s`.
pub fn elapsed(d: Duration) -> String {
    let s = d.as_secs();
    match s {
        0..=59 => format!("{:.1}s", d.as_secs_f64()),
        60..=3599 => format!("{}m{:02}s", s / 60, s % 60),
        _ => format!("{}h{:02}m{:02}s", s / 3600, s % 3600 / 60, s % 60),
    }
}

/// Instructions in millions, to two places: `1,237.27 M`.
pub fn millions(n: u64) -> String {
    let m = n as f64 / 1e6;
    let whole = format!("{:.2}", m);
    let (int, frac) = whole.split_once('.').unwrap_or((&whole, "00"));
    let mut grouped = String::new();
    for (i, c) in int.chars().enumerate() {
        if i > 0 && (int.len() - i) % 3 == 0 {
            grouped.push(',');
        }
        grouped.push(c);
    }
    format!("{grouped}.{frac} M")
}

pub(crate) fn esc(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

pub(crate) const CSS: &str = ":root{--bg:#fbfbf9;--fg:#1d1d1b;--mute:#6b6b66;--line:#e2e1dc;--pass:#1f7a3a;--fail:#b3261e;--skip:#8a6d00;--code:#f1f0ec}\
@media (prefers-color-scheme:dark){:root{--bg:#161615;--fg:#e9e8e3;--mute:#9a9992;--line:#33322f;--pass:#5cc27a;--fail:#ff8a80;--skip:#e0c25a;--code:#222220}}\
body{background:var(--bg);color:var(--fg);font:15px/1.45 system-ui,sans-serif;max-width:1000px;margin:0 auto;padding:16px}\
h1{font-size:1.5em;margin:.2em 0}h2{font-size:1.15em;margin-top:2em;border-top:1px solid var(--line);padding-top:1em}\
header p,small,.logs{color:var(--mute)}table{border-collapse:collapse;width:100%;margin:.5em 0;display:block;overflow-x:auto}\
th,td{text-align:left;padding:4px 10px 4px 0;border-bottom:1px solid var(--line);vertical-align:top}th{font-weight:600;color:var(--mute)}\
.v{font-weight:700}.v.pass{color:var(--pass)}.v.fail{color:var(--fail)}.v.not-run{color:var(--skip)}\
.why{color:var(--fail);font-weight:600}pre{background:var(--code);padding:10px;overflow-x:auto;font:13px/1.25 ui-monospace,monospace}\
code{background:var(--code);padding:0 3px}a{color:inherit}";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_read_as_a_person_reads_them() {
        assert_eq!(millions(1_237_270_000), "1,237.27 M");
        assert_eq!(millions(42_142_781), "42.14 M");
        assert_eq!(elapsed(Duration::from_secs(3723)), "1h02m03s");
        assert_eq!(elapsed(Duration::from_secs(245)), "4m05s");
    }

    #[test]
    fn a_run_with_a_phase_not_run_fails_and_says_so() {
        let r = RunReport {
            pack: "p".into(),
            release: "R<1>".into(),
            started: "now".into(),
            solstice: "solstice x".into(),
            media: vec![],
            phases: vec![PhaseReport { number: 1, title: "one".into(), outcome: None, refused: None, kept: None, keep_failed: None, goes_on: false, standby: false }],
        };
        assert_eq!(r.verdict(), "FAIL");
        assert!(r.junit().contains("<skipped/>"));
        assert!(r.html().contains("R&lt;1&gt;"));
    }

    #[test]
    fn a_phase_whose_expectations_did_not_all_hold_fails_and_says_which() {
        use crate::engine::{Expectation, FailKind, Failure, Found};
        let unmet = |line: usize, message: &str| Found::Unmet(Failure { kind: FailKind::Expect, message: message.into(), line, screen: vec!["Jobs".into()] });
        let outcome = Outcome {
            steps: vec![],
            failure: None,
            expectations: vec![
                Expectation { step: Some(0), found: unmet(127, "13 s apart") },
                Expectation { step: Some(1), found: Found::Met { line: 129, finding: "7 s apart".into() } },
                Expectation { step: None, found: unmet(131, "no clock") },
            ],
            exit: None,
            stop: None,
            wall: Duration::from_secs(60),
            last_step: 0,
            srcs: vec![],
        };
        let p = PhaseReport { number: 3, title: "a normal IPL".into(), outcome: Some(outcome), refused: None, kept: None, keep_failed: None, goes_on: false, standby: true };
        assert_eq!(p.verdict(), "FAIL");
        assert_eq!(p.why().unwrap(), "EXPECT FAILED at pack line 127: 13 s apart; and 1 expectation more did not hold");
        let r = RunReport { pack: "p".into(), release: "R".into(), started: "now".into(), solstice: "s".into(), media: vec![], phases: vec![p] };
        let summary = r.summary();
        let q = &summary.get("phases").and_then(|v| v.as_array()).unwrap()[0];
        assert_eq!(q.get("completed").and_then(Value::as_bool), Some(true));
        assert_eq!(q.get("failure_kind").and_then(Value::as_str), Some("EXPECT FAILED"));
        let met: Vec<Option<bool>> = q.get("expectations").and_then(|v| v.as_array()).unwrap().iter().map(|e| e.get("met").and_then(Value::as_bool)).collect();
        assert_eq!(met, [Some(false), Some(true), Some(false)]);
        assert!(r.junit().contains("EXPECT FAILED at pack line 131: no clock"));
        let html = r.html();
        assert!(html.contains("<p class=\"why\">EXPECT FAILED at pack line 127: 13 s apart</p>"), "{html}");
        assert!(html.contains("While the run's end was waited for: line 131: EXPECT FAILED: no clock"), "{html}");
    }

    #[test]
    fn a_phase_that_ended_in_a_machine_check_says_so_with_the_stop() {
        use crate::engine::{FailKind, Failure};
        use crate::machine::Exit;
        let stop = "MACHINE CHECK: HWA pin count underflow of frame 000100 (VA 0000000001000100): 0";
        let message = format!("the run ended GUEST (exit 4): {stop}; the pack says the system powers the machine off");
        let outcome = Outcome {
            steps: vec![],
            failure: Some(Failure { kind: FailKind::Stopped, message, line: 40, screen: vec![] }),
            expectations: vec![],
            exit: Some(Exit::Class(solstice_system::stops::Class::Guest)),
            stop: Some(stop.into()),
            wall: Duration::from_secs(60),
            last_step: 0,
            srcs: vec![],
        };
        let p = PhaseReport { number: 2, title: "power down".into(), outcome: Some(outcome), refused: None, kept: None, keep_failed: None, goes_on: false, standby: false };
        let r = RunReport { pack: "p".into(), release: "R".into(), started: "now".into(), solstice: "s".into(), media: vec![], phases: vec![p] };
        let summary = r.summary();
        let q = &summary.get("phases").and_then(|v| v.as_array()).unwrap()[0];
        assert_eq!(q.get("verdict").and_then(Value::as_str), Some("FAIL"));
        assert_eq!(q.get("exit").and_then(Value::as_str), Some("GUEST (exit 4)"));
        assert_eq!(q.get("stop").and_then(Value::as_str), Some(stop));
        assert!(q.get("failure").and_then(Value::as_str).is_some_and(|f| f.starts_with("STOPPED at pack line 40: the run ended GUEST (exit 4): MACHINE CHECK: HWA")), "{}", summary.dump());
        assert!(r.html().contains("MACHINE CHECK: HWA pin count underflow"));
    }

    #[test]
    fn a_phase_whose_disk_could_not_be_kept_fails_and_says_why() {
        let outcome = Outcome { steps: vec![], failure: None, expectations: vec![], exit: None, stop: None, wall: Duration::from_secs(60), last_step: 0, srcs: vec![] };
        let why = "the disk could not be kept as kept/installed: No space left on device";
        let p = PhaseReport { number: 1, title: "install".into(), outcome: Some(outcome), refused: None, kept: None, keep_failed: Some(why.into()), goes_on: false, standby: false };
        assert_eq!(p.verdict(), "FAIL", "the phase that starts from the disk would fail far from the cause");
        assert_eq!(p.why().as_deref(), Some(why));
        let r = RunReport { pack: "p".into(), release: "R".into(), started: "now".into(), solstice: "s".into(), media: vec![], phases: vec![p] };
        assert_eq!(r.verdict(), "FAIL");
        let summary = r.summary();
        let q = &summary.get("phases").and_then(|v| v.as_array()).unwrap()[0];
        assert_eq!(q.get("keep_failed").and_then(Value::as_str), Some(why));
        assert!(r.junit().contains(&format!("<failure message=\"{why}\"")), "{}", r.junit());
        assert!(r.html().contains(&format!("<p class=\"why\">{why}</p>")));
    }
}
