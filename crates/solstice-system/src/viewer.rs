//! The viewer's side of the front panel's wire: what a picture of the panel knows, read from the
//! lines a running machine serves on the panel's port (`feed`).
//!
//! ```text
//!     PANEL| step N  fn11 XXXXXXXX [fn12 ...] ...    a display the panel took
//!     ACT| fs ...  /  ACT| M ...                      the meters' full scales and declarations
//!     ACT| S <t> key:value ...                        one cumulative sample
//!     MACHINE| <fact> ...                             one chassis fact, re-sent when it changes
//! ```
//!
//! [`Readout`] is the panel's state: the display on the glass ([`parse_display`]), the activity
//! meters ([`Meters`]) and the chassis ([`Facts`]).  The meters know nothing about which metrics
//! exist: a metric with a full scale is a ten-lamp bar, one without is a readout cell, and one
//! that is another's operation count (`blink_for`) blinks that one's lamp.  Rates are taken
//! over [`WINDOW`] seconds of samples; the bar rises at once and falls at [`DECAY`] lamps a
//! second, the peak lamp holds [`PEAK_HOLD`] seconds and then falls at [`PEAK_DECAY`].  The
//! numbers are the panel window's, so the terminal and the window agree on a given wire.
//!
//! Nothing here reads a clock: every call that needs the time is given it, the sample clock or
//! the wall's.

use std::collections::{BTreeMap, HashMap, VecDeque};

use crate::panel_feed::{self, KEYS, LOOPBACK, PREFIX};

/// Seconds of samples a rate is taken over.
pub const WINDOW: f64 = 0.5;
/// The line that carries the highest each bar has read on the run: `ACT| H key:value ...`.
pub const HIGHS: &str = "ACT| H ";
/// Lamps per second the bar falls.
pub const DECAY: f64 = 14.0;
/// Seconds the peak lamp sits before it falls.
pub const PEAK_HOLD: f64 = 1.0;
/// Lamps per second the peak falls after the hold.
pub const PEAK_DECAY: f64 = 6.0;
/// Seconds a lamp stays lit after the thing it watches moved.
pub const LAMP_ON: f64 = 0.15;
/// A sanity bound on declared cells.
pub const MAX_CELLS: usize = 24;
/// The printer's bar: the jobs and pages the printers have printed go beside it.
pub const PRINTER_BAR: &str = "prtb";
/// The disk units' own metrics: a lamp each on the MACHINE glass, neither a bar nor a cell.
pub const DASD_UNIT_GROUP: &str = "dasd-unit";

/// Disk unit `n`'s metric (n from 0, the DASD facts' index).
pub fn dasd_unit_key(n: usize) -> String {
    format!("dasd{n}")
}
/// Rows are grouped: the processor and its interrupts together, then the units, the LAN port,
/// the printers, the bus, the console.  An unknown group sorts last.
pub const GROUP_ORDER: [&str; 6] = ["machine", "storage", "lan", "printer", "bus", "console"];

// ---- the display ------------------------------------------------------------------------------

/// One display the panel took: the step it was posted at, its words by function, what follows
/// the words, and who posted it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Display {
    pub step: u64,
    pub words: BTreeMap<u32, u32>,
    pub cls: String,
    pub poster: String,
}

/// Every `fn1D XXXXXXXX` in `text`: (start, end, function, word).
fn fn_words(text: &str) -> Vec<(usize, usize, u32, u32)> {
    let b = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i + 4 <= b.len() {
        if b[i] == b'f' && b[i + 1] == b'n' && b[i + 2] == b'1' && b[i + 3].is_ascii_digit() {
            let mut j = i + 4;
            while j < b.len() && b[j].is_ascii_whitespace() && b[j] != b'\n' {
                j += 1;
            }
            if j > i + 4 && j + 8 <= b.len() && b[j..j + 8].iter().all(u8::is_ascii_hexdigit) {
                let word = u32::from_str_radix(&text[j..j + 8], 16).unwrap_or(0);
                out.push((i, j + 8, 10 + u32::from(b[i + 3] - b'0'), word));
                i = j + 8;
                continue;
            }
        }
        i += 1;
    }
    out
}

/// A `PANEL|` display line, or `None` for any other line (or one without function 11).
/// A cleared display (`PANEL| step N clear`): the step it was cleared at.
pub fn parse_clear(line: &str) -> Option<u64> {
    let rest = line.trim_end_matches(['\n', '\r']).split_once("PANEL|")?.1.trim_start();
    let digits = rest.strip_prefix("step")?.trim_start();
    let n = digits.bytes().take_while(u8::is_ascii_digit).count();
    (n > 0 && digits[n..].trim() == "clear").then(|| digits[..n].parse().ok()).flatten()
}

pub fn parse_display(line: &str) -> Option<Display> {
    let line = line.trim_end_matches(['\n', '\r']);
    let mut at = 0;
    while let Some(found) = line[at..].find("PANEL|") {
        let start = at + found;
        at = start + 1;
        let rest = &line[start + 6..];
        let after = rest.trim_start();
        if after.len() == rest.len() {
            continue;
        }
        let Some(after) = after.strip_prefix("step") else { continue };
        let digits = after.trim_start();
        if digits.len() == after.len() {
            continue;
        }
        let n = digits.bytes().take_while(u8::is_ascii_digit).count();
        let tail = &digits[n..];
        let text = tail.trim_start();
        if n == 0 || text.len() == tail.len() {
            continue;
        }
        let Ok(step) = digits[..n].parse::<u64>() else { continue };
        let words: BTreeMap<u32, u32> = fn_words(text).into_iter().map(|(_, _, f, w)| (f, w)).collect();
        if !words.contains_key(&11) {
            return None;
        }
        let (body, poster) = match text.rfind(" from ") {
            Some(p) => (&text[..p], text[p + 6..].trim().to_string()),
            None => (text, String::new()),
        };
        let after_words = fn_words(body).last().map_or(body, |(_, end, _, _)| &body[*end..]);
        let cls = after_words.replace("(same)", "").trim().to_string();
        return Some(Display { step, words, cls, poster });
    }
    None
}

// ---- the meters' declarations and samples ----------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Counter,
    Gauge,
    /// A state shown as its lamp alone: lit while its value is not 0, no number beside it.
    Lamp,
}

/// One declared metric, as its `ACT| M` line says.
#[derive(Clone, Debug, PartialEq)]
pub struct Metric {
    pub key: String,
    pub label: String,
    pub kind: Kind,
    pub unit: String,
    pub scale: Option<f64>,
    pub group: String,
    pub blink_for: Option<String>,
}

impl Metric {
    /// A metric drawn as a bar: one with a full scale that is no other's operation count.
    pub fn is_bar(&self) -> bool {
        self.scale.is_some_and(|s| s != 0.0) && self.blink_for.is_none()
    }

    /// A readout cell: no full scale, no other's operation count, not a disk unit's lamp.
    pub fn is_cell(&self) -> bool {
        !self.scale.is_some_and(|s| s != 0.0) && self.blink_for.is_none() && self.group != DASD_UNIT_GROUP
    }
}

/// `ACT| M <key> <kind> <unit> <scale|-> <group> <blink_for|-> <label...>`, or `None`.
pub fn parse_declaration(line: &str) -> Option<Metric> {
    let at = line.find("ACT| M ")?;
    let rest = line[at + 7..].trim_end_matches('\n');
    let bits: Vec<&str> = rest.splitn(7, ' ').collect();
    if bits.len() < 7 {
        return None;
    }
    let kind = match bits[1] {
        "counter" => Kind::Counter,
        "gauge" => Kind::Gauge,
        "lamp" => Kind::Lamp,
        _ => return None,
    };
    let scale = if bits[3] == "-" { None } else { Some(bits[3].parse::<f64>().ok()?) };
    Some(Metric {
        key: bits[0].to_string(),
        label: bits[6].to_string(),
        kind,
        unit: bits[2].to_string(),
        scale,
        group: bits[4].to_string(),
        blink_for: (bits[5] != "-").then(|| bits[5].to_string()),
    })
}

/// `ACT| S <t> k:v ...` -> (t, the values in the line's order), or `None`.
pub fn parse_sample(line: &str) -> Option<(f64, Vec<(String, f64)>)> {
    let at = line.find("ACT| S ")?;
    let mut words = line[at + 7..].split_whitespace();
    let t = words.next()?.parse::<f64>().ok()?;
    let values = words
        .filter_map(|w| {
            let (k, v) = w.split_once(':')?;
            if k.is_empty() || v.is_empty() {
                return None;
            }
            Some((k.to_string(), v.parse::<f64>().ok()?))
        })
        .collect();
    Some((t, values))
}

// ---- the meters ---------------------------------------------------------------------------

/// Everything the glass shows below the display: the declared metrics, their cumulative values,
/// the rates and the meters' ballistics.
#[derive(Clone, Debug, Default)]
pub struct Meters {
    /// In declaration order; a second declaration of a key replaces it in place.
    pub metrics: Vec<Metric>,
    samples: VecDeque<(f64, HashMap<String, f64>)>,
    /// A counter's rate per second.
    pub rate: HashMap<String, f64>,
    /// The latest cumulative value, or a gauge's level.
    pub value: HashMap<String, f64>,
    /// The highest a bar's metric has read on the run: its full scale.  The machine says it
    /// ([`HIGHS`]); a viewer of a wire without those lines keeps its own since it joined.
    pub high: HashMap<String, f64>,
    /// The declared full scales stand instead: lamp 10 is the declaration's.
    pub declared_scales: bool,
    /// A bar's displayed level, 0..10.
    pub level: HashMap<String, f64>,
    pub peak: HashMap<String, f64>,
    peak_t: HashMap<String, f64>,
    /// The sample clock when this metric last changed.
    moved_t: HashMap<String, f64>,
    /// The sample clock.
    pub t: f64,
    /// (wall, sample clock) at the last sample: the clock runs on from there.
    wall: Option<(f64, f64)>,
    /// Samples taken.
    pub n: u64,
    pub live: bool,
}

fn get(map: &HashMap<String, f64>, key: &str, default: f64) -> f64 {
    map.get(key).copied().unwrap_or(default)
}

impl Meters {
    pub fn declare(&mut self, m: Metric) {
        let key = m.key.clone();
        match self.metrics.iter_mut().find(|x| x.key == key) {
            Some(slot) => *slot = m,
            None => self.metrics.push(m),
        }
        self.level.entry(key.clone()).or_insert(0.0);
        self.peak.entry(key.clone()).or_insert(0.0);
        self.peak_t.entry(key.clone()).or_insert(0.0);
        self.moved_t.entry(key).or_insert(-1.0);
    }

    pub fn metric(&self, key: &str) -> Option<&Metric> {
        self.metrics.iter().find(|m| m.key == key)
    }

    /// Stable by [`GROUP_ORDER`]: declaration order inside a group, anything unknown last.
    fn grouped<'a>(ms: impl Iterator<Item = &'a Metric>) -> Vec<&'a Metric> {
        let mut out: Vec<&Metric> = ms.collect();
        out.sort_by_key(|m| GROUP_ORDER.iter().position(|g| *g == m.group).unwrap_or(GROUP_ORDER.len()));
        out
    }

    /// The declared metrics that carry a full scale.
    pub fn bars(&self) -> Vec<&Metric> {
        Self::grouped(self.metrics.iter().filter(|m| m.is_bar()))
    }

    /// The declared metrics with no full scale: a readout, not a bar.
    pub fn cells(&self) -> Vec<&Metric> {
        Self::grouped(self.metrics.iter().filter(|m| m.is_cell()))
    }

    /// The key whose movement blinks `key`'s lamp: its operation count if one was declared,
    /// else itself.
    pub fn blinker<'a>(&'a self, key: &'a str) -> &'a str {
        self.metrics.iter().find(|m| m.blink_for.as_deref() == Some(key)).map_or(key, |m| m.key.as_str())
    }

    fn bar_keys(&self) -> Vec<String> {
        self.bars().into_iter().map(|m| m.key.clone()).collect()
    }

    /// One cumulative sample at sample clock `t`, taken when the wall clock read `wall`.
    pub fn sample(&mut self, t: f64, values: &[(String, f64)], wall: f64) {
        if self.samples.back().is_some_and(|(last, _)| t < *last) {
            self.samples.clear(); // a restarted feed
        }
        if self.n != 0 {
            self.animate(t); // release, on the sample clock
        }
        let prev = self.samples.back().map(|(_, v)| v.clone());
        self.samples.push_back((t, values.iter().cloned().collect()));
        while self.samples.len() > 2 && self.samples[1].0 <= t - WINDOW {
            self.samples.pop_front();
        }
        let (t0, first) = self.samples.front().map(|(t0, v)| (*t0, v.clone())).unwrap_or_default();
        let dt = t - t0;
        for (key, v) in values {
            self.value.insert(key.clone(), *v);
            let Some(kind) = self.metric(key).map(|m| m.kind) else { continue };
            if kind != Kind::Gauge && dt > 0.0 {
                if let Some(f) = first.get(key) {
                    self.rate.insert(key.clone(), (v - f) / dt);
                }
            }
            if let Some(prev) = &prev {
                if prev.get(key) != Some(v) {
                    self.moved_t.insert(key.clone(), t);
                }
            }
        }
        for key in self.bar_keys() {
            // the bar rescales itself: lamp 10 is the most the run has shown
            let shown = self.shown(&key);
            if shown > get(&self.high, &key, 0.0) {
                self.high.insert(key.clone(), shown);
            }
            let target = self.target(&key);
            if target > get(&self.level, &key, 0.0) {
                self.level.insert(key.clone(), target); // instant attack
            }
            if target >= get(&self.peak, &key, 0.0) {
                self.peak.insert(key.clone(), target);
                self.peak_t.insert(key, t);
            }
        }
        self.t = t;
        self.wall = Some((wall, t));
        self.n += 1;
        self.live = true;
    }

    /// The wire ended: the rates are zero.
    pub fn ended(&mut self) {
        self.live = false;
        for v in self.rate.values_mut() {
            *v = 0.0;
        }
    }

    /// The sample clock at the wall clock `wall`: the last sample's, run on.
    pub fn clock(&self, wall: f64) -> f64 {
        match self.wall {
            None => self.t,
            Some((w0, t0)) => t0 + (wall - w0).max(0.0),
        }
    }

    /// What a row displays: a counter's rate, a gauge's level.
    pub fn shown(&self, key: &str) -> f64 {
        match self.metric(key) {
            None => 0.0,
            Some(m) if m.kind == Kind::Gauge => get(&self.value, key, 0.0),
            Some(_) => get(&self.rate, key, 0.0),
        }
    }

    /// The bars' highs as the wire carries them, in the bars' order: `ACT| H key:value ...`.
    pub fn highs_line(&self) -> String {
        let mut line = HIGHS.trim_end().to_string();
        for m in self.bars() {
            if let Some(h) = self.high.get(&m.key).filter(|h| **h > 0.0) {
                line.push_str(&format!(" {}:{}", m.key, h.round()));
            }
        }
        line
    }

    /// The highs the machine says ([`HIGHS`]): the run's, whenever this viewer joined.
    fn take_highs(&mut self, rest: &str) {
        for (key, v) in rest.split_whitespace().filter_map(|kv| kv.split_once(':')) {
            if let Ok(v) = v.parse::<f64>() {
                self.high.insert(key.to_string(), v);
            }
        }
    }

    /// A bar's full scale, what lamp 10 stands for: the highest its metric has read on the
    /// run, or the declared one until it has read anything.
    pub fn full_scale(&self, key: &str) -> Option<f64> {
        let declared = self.metric(key).and_then(|m| m.scale).filter(|s| *s != 0.0)?;
        if self.declared_scales {
            return Some(declared);
        }
        Some(self.high.get(key).copied().filter(|h| *h > 0.0).unwrap_or(declared))
    }

    /// The level a bar is driven to: any activity lights lamp 1.
    pub fn target(&self, key: &str) -> f64 {
        let v = self.shown(key);
        match self.full_scale(key) {
            Some(scale) if v > 0.0 => (10.0 * v / scale).clamp(1.0, 10.0),
            _ => 0.0,
        }
    }

    /// Run the ballistics to `now` (the sample clock).  True when a level or a peak moved.
    pub fn animate(&mut self, now: f64) -> bool {
        let dt = (now - self.t).max(0.0);
        self.t = now;
        let mut changed = false;
        for k in self.bar_keys() {
            let target = self.target(&k);
            let level = get(&self.level, &k, 0.0);
            let lvl = target.max(level - DECAY * dt);
            if (lvl - level).abs() > 1e-9 {
                self.level.insert(k.clone(), lvl);
                changed = true;
            }
            if now - get(&self.peak_t, &k, 0.0) > PEAK_HOLD {
                let peak = get(&self.peak, &k, 0.0);
                let pk = lvl.max(peak - PEAK_DECAY * dt);
                if (pk - peak).abs() > 1e-9 {
                    self.peak.insert(k, pk);
                    changed = true;
                }
            }
        }
        changed
    }

    /// Lamps lit on `key`'s bar.
    pub fn lit(&self, key: &str) -> usize {
        (get(&self.level, key, 0.0) + 0.5) as usize
    }

    /// The peak-hold lamp, 1..10 (0: none).
    pub fn peak_led(&self, key: &str) -> usize {
        (get(&self.peak, key, 0.0) + 0.5) as usize
    }

    /// Whether disk unit `n`'s activity lamp is lit at `now`; `None` when the wire declares no
    /// metric for it (a run that does not count per unit has no lamp to show).
    pub fn unit_lamp(&self, n: usize, now: f64) -> Option<bool> {
        let key = dasd_unit_key(n);
        self.metric(&key).map(|_| self.lamp(&key, now))
    }

    /// Whether `key`'s lamp is lit at `now`: what it watches moved within [`LAMP_ON`].
    pub fn lamp(&self, key: &str, now: f64) -> bool {
        // a lamp metric (IDLE) is a state: lit while the last sample says so
        if self.metric(key).is_some_and(|m| m.kind == Kind::Lamp) {
            return get(&self.value, key, 0.0) != 0.0;
        }
        let d = now - get(&self.moved_t, self.blinker(key), -1.0);
        (0.0..=LAMP_ON).contains(&d)
    }
}

/// A cumulative total in a readout cell: the order of magnitude, and that it is moving.
pub fn fmt_total(v: f64) -> String {
    let v = v.trunc();
    if v >= 10_000_000.0 {
        format!("{:.1}M", v / 1e6)
    } else if v >= 100_000.0 {
        format!("{:.0}k", v / 1e3)
    } else {
        format!("{}", v as i64)
    }
}

/// A number in the metric's own unit: a counter's rate per second, a gauge's level.
pub fn fmt_value(m: &Metric, v: f64) -> String {
    if m.kind == Kind::Gauge {
        if m.unit == "waiting" {
            return if v != 0.0 { "WAITING".to_string() } else { "--".to_string() };
        }
        return if v.fract() == 0.0 { format!("{}", v as i64) } else { format!("{v:.1}") };
    }
    match m.unit.as_str() {
        "instructions" if v < 9_950_000.0 => format!("{:.0}k/s", v / 1000.0),
        "instructions" => format!("{:.1}M/s", v / 1e6),
        "bytes" if v >= 1048576.0 => format!("{:.1} MB/s", v / 1048576.0),
        "bytes" => format!("{:.0} KB/s", v / 1024.0),
        _ if v != 0.0 && v < 1.0 => format!("{v:.1}/s"),
        _ => format!("{v:.0}/s"),
    }
}

// ---- the chassis ----------------------------------------------------------------------------

/// One chassis fact, as its `MACHINE|` line says.
#[derive(Clone, Debug, PartialEq)]
pub enum Fact {
    Machine { name: String, dir: String },
    State { state: String, step: u64, wall: f64 },
    Console { port: Option<u32>, clients: u64, station: Option<String>, addresses: Vec<String>, terminal: bool },
    Dasd { path: Option<String>, locked: bool, unit: Option<String>, index: usize },
    Optical { path: Option<String>, volume: Option<String> },
    Tape { path: Option<String>, volume: Option<String> },
    /// A System/38's diskette magazine or I/O slot (`M1`, `M2`, `S1`-`S3`): each diskette it
    /// holds, its position, volume and file; empty when it holds none.
    Diskette { place: String, held: Vec<HeldOnPanel> },
    /// A twinax printer: its address, its device, whether a writer holds it, the jobs begun and
    /// pages printed on in the run, the folder its jobs go into.
    Printer { address: String, device: String, bound: bool, jobs: u64, pages: u64, output: String },
    Lan { tap: Option<String>, mac: Option<String>, up: bool, failed: bool, ended: bool },
    Sp { serial: Option<String>, model: Option<String> },
    /// The guest's clock less the host's, in seconds.
    Clock { offset: f64 },
    Panel { keylock: String, ipl_type: String },
    /// The control panel's own display: the characters the machine's panel shows.
    Lcd { text: String },
    Notice { text: Option<String> },
    /// The program the run is, as `solstice --version` says it.
    Version { line: String },
    /// The System/38's operator/service panel.
    S38(crate::panel_feed::S38Line),
}

/// A diskette as the panel shows it: its position (1-23), its volume, the file it is kept in.
#[derive(Clone, Debug, PartialEq)]
pub struct HeldOnPanel {
    pub position: u8,
    pub volume: Option<String>,
    pub file: Option<String>,
}

/// In standby the power lamp flashes every `.0` seconds for `.1` seconds.
pub const STANDBY_FLASH: (f64, f64) = (2.0, 0.25);

/// The words of `s` with where each starts and ends.
fn spans(s: &str) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut start = None;
    for (i, c) in s.char_indices() {
        match (c.is_whitespace(), start) {
            (true, Some(st)) => {
                out.push((st, i));
                start = None;
            }
            (false, None) => start = Some(i),
            _ => {}
        }
    }
    if let Some(st) = start {
        out.push((st, s.len()));
    }
    out
}

fn none_if(word: &str, empty: &str) -> Option<String> {
    (word != empty).then(|| word.to_string())
}

/// A `MACHINE|` line -> its key and fact, or `None` for any other line (or a malformed one).
pub fn parse_fact(line: &str) -> Option<(&'static str, Fact)> {
    let line = line.trim_end_matches('\n');
    let key = panel_feed::key_of(line)?;
    let body = &line[PREFIX.len()..];
    let sp = spans(body);
    let w: Vec<&str> = sp.iter().map(|(a, b)| &body[*a..*b]).collect();
    // the words after the key, and the text from word `i` to word `j` (inclusive) as written
    let between = |i: usize, j: usize| &body[sp[i].0..sp[j].1];
    let fact = match key {
        "machine" if w.len() >= 3 => Fact::Machine { name: w[1].to_string(), dir: between(2, w.len() - 1).to_string() },
        "state" if w.len() == 4 => {
            if !panel_feed::STATES.contains(&w[1]) || !w[2].bytes().all(|b| b.is_ascii_digit()) || !w[3].bytes().all(|b| b.is_ascii_digit() || b == b'.') {
                return None;
            }
            Fact::State { state: w[1].to_string(), step: w[2].parse().ok()?, wall: w[3].parse().ok()? }
        }
        "console" if w.len() >= 5 && w[1] == "port" && w[3] == "clients" => {
            let port = if w[2] == "none" { None } else { Some(w[2].parse().ok()?) };
            let clients = w[4].parse().ok()?;
            let (mut station, mut addresses, mut i) = (None, vec![LOOPBACK.to_string()], 5);
            if w.get(i) == Some(&"station") && w.len() > i + 1 {
                station = Some(w[i + 1].to_string());
                i += 2;
            }
            if w.get(i) == Some(&"address") && w.len() > i + 1 {
                addresses = w[i + 1].split(',').map(str::to_string).collect();
                i += 2;
            }
            let terminal = w.get(i) == Some(&"terminal");
            if terminal {
                i += 1;
            }
            if i != w.len() {
                return None;
            }
            Fact::Console { port, clients, station, addresses, terminal }
        }
        "dasd" if w.len() >= 3 => {
            let mut end = w.len();
            let mut index = 0;
            if end >= 5 && w[end - 2] == "n" && w[end - 1].bytes().all(|b| b.is_ascii_digit()) {
                index = w[end - 1].parse().ok()?;
                end -= 2;
            }
            let mut unit = None;
            if end >= 5 && w[end - 2] == "unit" {
                unit = Some(w[end - 1].to_string());
                end -= 2;
            }
            if end < 3 || !matches!(w[end - 1], "locked" | "free") {
                return None;
            }
            Fact::Dasd { path: none_if(between(1, end - 2), "none"), locked: w[end - 1] == "locked", unit, index }
        }
        "optical" | "tape" if w.len() >= 4 && w[w.len() - 2] == "volume" => {
            let path = none_if(between(1, w.len() - 3), "none");
            let volume = none_if(w[w.len() - 1], "-");
            if key == "optical" { Fact::Optical { path, volume } } else { Fact::Tape { path, volume } }
        }
        "diskette" if w.len() >= 2 && (w.len() - 2) % 3 == 0 => Fact::Diskette {
            place: w[1].to_string(),
            held: w[2..]
                .chunks(3)
                .map(|d| Some(HeldOnPanel { position: d[0].parse().ok()?, volume: none_if(d[1], "-"), file: none_if(d[2], "-") }))
                .collect::<Option<Vec<_>>>()?,
        },
        "printer" if w.len() >= 10 && matches!(w[3], "bound" | "unbound") && w[4] == "jobs" && w[6] == "pages" && w[8] == "output" => Fact::Printer {
            address: w[1].to_string(),
            device: w[2].to_string(),
            bound: w[3] == "bound",
            jobs: w[5].parse().ok()?,
            pages: w[7].parse().ok()?,
            output: between(9, w.len() - 1).to_string(),
        },
        "lan" if w.len() >= 6 && w[2] == "mac" && w[4] == "link" && matches!(w[5], "up" | "down") => {
            let tail = &w[6..];
            let (failed, ended) = match tail {
                [] => (false, false),
                ["adapter", "failed"] => (true, false),
                ["wire", "ended"] => (false, true),
                ["adapter", "failed", "wire", "ended"] => (true, true),
                _ => return None,
            };
            Fact::Lan { tap: none_if(w[1], "none"), mac: none_if(w[3], "-"), up: w[5] == "up", failed, ended }
        }
        "sp" if w.len() == 5 && w[1] == "serial" && w[3] == "model" => Fact::Sp { serial: none_if(w[2], "-"), model: none_if(w[4], "-") },
        "clock" if w.len() == 3 && w[1] == "offset" => Fact::Clock { offset: w[2].parse().ok().filter(|o: &f64| o.is_finite())? },
        "panel" if w.len() == 5 && w[1] == "keylock" && w[3] == "ipl" => Fact::Panel { keylock: w[2].to_string(), ipl_type: w[4].to_string() },
        "lcd" if w.len() == 2 => Fact::Lcd { text: w[1].replace('_', " ") },
        "notice" if w.len() >= 2 => Fact::Notice { text: none_if(between(1, w.len() - 1), "-") },
        "version" if w.len() >= 2 => Fact::Version { line: between(1, w.len() - 1).to_string() },
        "s38" if s38_words(&w).is_some() => {
            let (auto_impl, w) = s38_words(&w)?;
            let hex = |s: &str| u8::from_str_radix(s, 16).ok().filter(|v| *v < 16);
            let on = |s: &str| match s {
                "on" => Some(true),
                "off" => Some(false),
                _ => None,
            };
            Fact::S38(crate::panel_feed::S38Line {
                left: hex(w[2])?,
                right: hex(w[3])?,
                maintenance: on(w[5])?,
                auto_impl,
                power: on(w[7])?,
                checks: none_if(w[9], "-").unwrap_or_default(),
                indicator: u16::from_str_radix(w[11], 16).ok().filter(|_| w[11].len() == 4)?,
                manual: on(w[13])?,
                run: on(w[15])?,
                io: on(w[17])?,
            })
        }
        _ => return None,
    };
    Some((key, fact))
}

/// An `s38` line's words without its `auto_impl on` (present only with the switch on), and
/// whether it was there; `None` when the line is not one.
fn s38_words<'a>(w: &[&'a str]) -> Option<(bool, Vec<&'a str>)> {
    let auto_impl = w.len() == 20 && w[6..8] == ["auto_impl", "on"];
    let w: Vec<&str> = if auto_impl { [&w[..6], &w[8..]].concat() } else { w.to_vec() };
    let named = w.len() == 18 && [w[1], w[4], w[6], w[8], w[10], w[12], w[14], w[16]] == ["switches", "maintenance", "power", "checks", "indicator", "manual", "run", "io"];
    named.then_some((auto_impl, w))
}

/// The MACHINE glass's row for the S/38 panel.
pub const S38_ROW: &str = "S/38";

/// The S/38 panel in a line: the switches by their positions' names, the lights lit.
pub fn s38_text(p: &crate::panel_feed::S38Line) -> String {
    use crate::s38_panel::{position_name, LEFT, RIGHT};
    let mut lit: Vec<String> = vec!["Control Supply".into()];
    if p.power {
        lit.push("Power On".into());
    }
    lit.extend(p.checks.split(',').filter(|c| !c.is_empty()).map(|c| format!("{} Check", if c == "sca" { "SCA".to_string() } else { format!("{}{}", c[..1].to_uppercase(), &c[1..]) })));
    for (on, name) in [(p.run, "Run"), (p.io, "I/O"), (p.manual, "Manual")] {
        if on {
            lit.push(name.into());
        }
    }
    format!(
        "switches {:X} {} / {:X} {}{}{}   lights {:04X}{}",
        p.left,
        position_name(&LEFT, p.left),
        p.right,
        position_name(&RIGHT, p.right),
        if p.maintenance { "   maintenance mode" } else { "" },
        if p.auto_impl { "   Auto-IMPL" } else { "" },
        p.indicator,
        if lit.is_empty() { String::new() } else { format!("   {}", lit.join(", ")) }
    )
}

/// One row of the MACHINE glass: its label, its text, its lamp; a disk unit row the units it
/// stands for (their indexes), each with an activity lamp beside the label.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChassisRow {
    pub label: String,
    pub text: String,
    pub lit: bool,
    pub units: Vec<usize>,
}

impl ChassisRow {
    fn of(label: &str, text: String, lit: bool) -> ChassisRow {
        ChassisRow { label: label.to_string(), text, lit, units: Vec::new() }
    }
}

/// What a viewer knows about the machine: the latest of each fact.
#[derive(Clone, Debug, Default)]
pub struct Facts {
    /// slot (`panel_feed::slot_of`) -> the fact
    pub facts: BTreeMap<String, Fact>,
    lines: BTreeMap<String, String>,
    /// The wire ended.
    pub ended: bool,
}

impl Facts {
    /// Feed one wire line.  Returns the key of the fact it changed, or `None`.
    pub fn apply(&mut self, line: &str) -> Option<&'static str> {
        let line = line.trim_end_matches('\n');
        let (key, fact) = parse_fact(line)?;
        let slot = panel_feed::slot_of(line).unwrap_or_else(|| key.to_string());
        self.facts.insert(slot.clone(), fact);
        let old = self.lines.insert(slot, line.to_string());
        (old.as_deref() != Some(line)).then_some(key)
    }

    pub fn get(&self, key: &str) -> Option<&Fact> {
        self.facts.get(key)
    }

    /// The machine directory the wire names.
    pub fn machine_dir(&self) -> Option<&str> {
        match self.get("machine") {
            Some(Fact::Machine { dir, .. }) => Some(dir),
            _ => None,
        }
    }

    /// The run's program, as its head shows it: the name, version and commit, and when it was
    /// built (`None` from a run that does not say).
    pub fn version(&self) -> Option<(&str, Option<&str>)> {
        let Some(Fact::Version { line }) = self.get("version") else { return None };
        let head = line.split(" (").next().unwrap_or(line);
        Some((head, line.split(", ").find(|part| part.starts_with("built "))))
    }

    /// Why the control panel's power off would be refused, said before it is asked: it is
    /// enabled with the processor powered and the keylock in manual (a System/38's panel has no
    /// keylock: with the system's power on).  `None`: it would be taken (or the panel does not
    /// know enough to say).
    pub fn power_off_refused(&self) -> Option<&'static str> {
        let s38 = self.get("s38").is_some();
        let normal = !s38 && matches!(self.get("panel"), Some(Fact::Panel { keylock, .. }) if keylock != "manual");
        match self.state() {
            Some("standby") => Some("the processor has no power"),
            Some("booting" | "running") if normal => Some("the keylock is in normal, not manual -- turn it to manual first"),
            _ => None,
        }
    }

    /// The power lamp at `wall`: steady while the processor has power, a brief flash every
    /// [`STANDBY_FLASH`] in standby -- as the control panel's own power light does -- and dark
    /// once the run has stopped; `None` before the run has said its state.
    pub fn power_lamp(&self, wall: f64) -> Option<bool> {
        Some(match self.state()? {
            "booting" | "running" => true,
            "standby" => wall.rem_euclid(STANDBY_FLASH.0) < STANDBY_FLASH.1,
            _ => false,
        })
    }

    pub fn state(&self) -> Option<&str> {
        match self.get("state") {
            Some(Fact::State { state, .. }) => Some(state),
            _ => None,
        }
    }

    /// Every disk unit's fact, the load source first.
    pub fn dasds(&self) -> Vec<&Fact> {
        let mut slots: Vec<(usize, &Fact)> = self
            .facts
            .iter()
            .filter(|(s, _)| s.split('#').next() == Some("dasd"))
            .map(|(s, f)| (s.split_once('#').and_then(|(_, n)| n.parse().ok()).unwrap_or(0), f))
            .collect();
        slots.sort_by_key(|(n, _)| *n);
        slots.into_iter().map(|(_, f)| f).collect()
    }

    /// Every diskette place's fact: the magazines, then the I/O slots.
    pub fn diskettes(&self) -> Vec<&Fact> {
        self.facts.iter().filter(|(s, _)| s.starts_with("diskette#")).map(|(_, f)| f).collect()
    }

    /// Every printer's fact, by address.
    pub fn printers(&self) -> Vec<&Fact> {
        self.facts.iter().filter(|(s, _)| s.starts_with("printer#")).map(|(_, f)| f).collect()
    }

    /// The jobs begun and pages printed on in the run, every printer's; `None` with no printer.
    pub fn printed(&self) -> Option<(u64, u64)> {
        let printers = self.printers();
        (!printers.is_empty()).then(|| {
            printers.iter().fold((0, 0), |(j, p), f| match f {
                Fact::Printer { jobs, pages, .. } => (j + jobs, p + pages),
                _ => (j, p),
            })
        })
    }

    /// The disk units as rows: one per directory their images share -- the units' models and
    /// how many of each, the directory, whether they are locked -- and a unit alone in its
    /// directory (or in memory) with its own path, the load source's row first.  The machine
    /// directory is its own row's, and not said again.
    fn dasd_rows(&self, keep: usize) -> Vec<ChassisRow> {
        /// A disk unit as its row reads it: its index, its image (`None`: in memory), its model,
        /// its lock.
        struct Unit<'a> {
            index: usize,
            path: Option<&'a str>,
            model: Option<&'a str>,
            locked: bool,
        }
        // each directory and the units in it, in the units' order; a unit in memory alone
        let mut groups: Vec<(Option<String>, Vec<Unit>)> = Vec::new();
        for d in self.dasds() {
            let Fact::Dasd { path, locked, unit, index } = d else { continue };
            let dir = path.as_deref().map(|p| p.rsplit_once('/').map_or(".", |(dir, _)| dir).to_string());
            let unit = Unit { index: *index, path: path.as_deref(), model: unit.as_deref(), locked: *locked };
            match groups.iter_mut().find(|(d, _)| *d == dir && dir.is_some()) {
                Some((_, units)) => units.push(unit),
                None => groups.push((dir, vec![unit])),
            }
        }
        groups
            .into_iter()
            .map(|(dir, units)| {
                // the units' lamps stand before the text: it has that much less room
                let keep = keep.saturating_sub(2 * units.len());
                let locked = units.iter().filter(|u| u.locked).count();
                let lock = match locked {
                    0 => "free".to_string(),
                    n if n == units.len() => "LOCKED".to_string(),
                    n => format!("LOCKED {n} of {}", units.len()),
                };
                let storage = self.machine_dir().map(|d| format!("{}/{}", d.trim_end_matches('/'), crate::assets::STORAGE));
                let ours = dir.is_some() && dir == storage;
                let text = match (dir, units.as_slice()) {
                    // in the machine's storage: the models, the directory being the machine's
                    (_, units) if ours => {
                        let mut models: Vec<(&str, usize)> = Vec::new();
                        for unit in units {
                            let m = unit.model.unwrap_or("unit");
                            match models.iter_mut().find(|(x, _)| *x == m) {
                                Some((_, n)) => *n += 1,
                                None => models.push((m, 1)),
                            }
                        }
                        models.iter().map(|(m, n)| if units.len() == 1 { m.to_string() } else { format!("{m} x{n}") }).collect::<Vec<String>>().join("  ")
                    }
                    (_, [unit]) => {
                        let where_ = unit.path.map_or_else(|| "none (in memory)".to_string(), |p| short(p, keep));
                        unit.model.map_or(where_.clone(), |m| format!("{m}   {where_}"))
                    }
                    (dir, _) => {
                        // each model and how many, in the units' order
                        let mut models: Vec<(&str, usize)> = Vec::new();
                        for unit in &units {
                            let m = unit.model.unwrap_or("unit");
                            match models.iter_mut().find(|(x, _)| *x == m) {
                                Some((_, n)) => *n += 1,
                                None => models.push((m, 1)),
                            }
                        }
                        let models = models.iter().map(|(m, n)| format!("{m} x{n}")).collect::<Vec<String>>().join("  ");
                        let room = row_room(keep, &[&models, &lock]);
                        format!("{models}   {}", short(dir.as_deref().unwrap_or("."), room))
                    }
                };
                ChassisRow { label: "DASD".to_string(), text: format!("{text}   {lock}"), lit: locked != 0, units: units.iter().map(|u| u.index).collect() }
            })
            .collect()
    }

    /// (label, text, lit) per fact the wire has sent, in the family's order: the chassis as the
    /// panel shows it.  A path is shortened to `keep` characters.  `wall` is the viewer's clock
    /// (seconds since the Unix epoch): the guest's clock is shown as it plus the run's offset,
    /// and the host's clock below it only when the two differ, by a second or more (the clock's
    /// resolution).
    pub fn chassis_rows(&self, keep: usize, wall: f64) -> Vec<ChassisRow> {
        let mut rows = Vec::new();
        for key in KEYS {
            if key == "dasd" {
                rows.extend(self.dasd_rows(keep));
                continue;
            }
            if key == "diskette" {
                // each magazine and I/O slot of a System/38's diskette drive: lit while it holds one
                for d in self.diskettes() {
                    let Fact::Diskette { place, held } = d else { continue };
                    rows.push(ChassisRow::of("DISKETTE", diskette_text(place, held, row_room(keep, &[place])), !held.is_empty()));
                }
                continue;
            }
            if key == "printer" {
                // the address, the device, the folder, what it printed: lit while a writer holds it
                for p in self.printers() {
                    let Fact::Printer { address, device, bound, output, .. } = p else { continue };
                    let room = row_room(keep, &[address, device]);
                    rows.push(ChassisRow::of("PRINTER", format!("{address}   {device}   {}", short(output, room)), *bound));
                }
                continue;
            }
            let Some(fact) = self.get(key) else { continue };
            let row = match fact {
                // the machine's directory whole, as far as the row has room: DIR, as the
                // commands name it
                Fact::Machine { dir, .. } => ("DIR", short(dir, row_room(keep, &[])), true),
                // the panel's head shows the state, large
                Fact::State { .. } => continue,
                Fact::Console { port, clients, station, addresses, terminal } => {
                    // a display of a controller on its own code is a plain terminal: telnet
                    let kind = if *terminal { "telnet" } else { "tn5250" };
                    let where_ = match port {
                        Some(p) => format!("{kind} {}   {clients} client{}", endpoints(addresses, *p), if *clients == 1 { "" } else { "s" }),
                        None => format!("no {kind} listener"),
                    };
                    let text = match station {
                        Some(s) => format!("{s}   {where_}"),
                        None => where_,
                    };
                    ("CONSOLE", text, *clients != 0)
                }
                Fact::Optical { path, volume } => match path {
                    Some(p) => ("OPTICAL", format!("{}   volume {}", short(p, keep), volume.as_deref().unwrap_or("-")), true),
                    None => ("OPTICAL", "no media".to_string(), false),
                },
                Fact::Tape { path, volume } => match path {
                    Some(p) => ("TAPE", format!("{}   volume {}", short(p, keep), volume.as_deref().unwrap_or("-")), true),
                    None => ("TAPE", "no cartridge".to_string(), false),
                },
                Fact::Lan { up, failed, ended, .. } => ("LAN", lan_text(fact, "   "), *up && !*failed && !*ended),
                Fact::Sp { serial, model } => {
                    ("SP", format!("serial {}   model {}", serial.as_deref().unwrap_or("-"), model.as_deref().unwrap_or("-")), true)
                }
                Fact::Clock { offset } => {
                    let (guest, host) = clock_texts(wall, *offset);
                    rows.push(ChassisRow::of("CLOCK", guest, true));
                    if let Some(host) = host {
                        rows.push(ChassisRow::of("HOST", host, false));
                    }
                    continue;
                }
                Fact::Panel { keylock, ipl_type } => ("PANEL", format!("keylock {}   IPL type {ipl_type}", keylock.to_uppercase()), true),
                Fact::Notice { text: Some(text) } => ("NOTICE", text.clone(), false),
                Fact::Notice { text: None } => continue,
                // the glass draws it
                Fact::Lcd { .. } => continue,
                // the panel's head says it
                Fact::Version { .. } => continue,
                Fact::Dasd { .. } | Fact::Printer { .. } | Fact::Diskette { .. } => continue,
                // the S/38 panel as a line, for a picture that does not draw it (the terminal's
                // glass draws it whole and leaves this row out)
                Fact::S38(p) => (S38_ROW, s38_text(p), p.power),
            };
            rows.push(ChassisRow::of(row.0, row.1, row.2));
        }
        rows
    }
}

/// The guest's clock at `wall` (the host's clock, seconds since the Unix epoch) with `offset`
/// seconds on it, in the host's zone at `wall`, and the host's own clock when the two differ by
/// a second or more -- with the offset beside it -- else `None`.
pub fn clock_texts(wall: f64, offset: f64) -> (String, Option<String>) {
    let at = |secs: f64| {
        let c = crate::sys::Civil::in_zone(secs.floor() as i64, Some(crate::sys::local_offset(wall.floor() as i64)));
        format!("{:04}-{:02}-{:02} {:02}:{:02}:{:02}", c.year, c.month, c.day, c.hour, c.minute, c.second)
    };
    let guest = at(wall + offset);
    let host = (offset.abs() >= 1.0).then(|| format!("{}   guest {}", at(wall), offset_words(offset)));
    (guest, host)
}

/// An offset as the HOST row says it: `+555 s`, `-1 h 02 m 03 s`.
fn offset_words(offset: f64) -> String {
    let sign = if offset < 0.0 { '-' } else { '+' };
    let s = offset.abs().round() as u64;
    match s {
        s if s < 60 => format!("{sign}{s} s"),
        s if s < 3600 => format!("{sign}{} m {:02} s", s / 60, s % 60),
        s => format!("{sign}{} h {:02} m {:02} s", s / 3600, s % 3600 / 60, s % 60),
    }
}

/// The room left for a row's path beside its other `parts` (each set off by three spaces): the
/// row as wide as a disk unit's with its model, `keep` for the path and `LOCKED`.
/// A diskette place's row: a magazine's diskettes by their slot in it (`M2   1 SLV2A  2 SLV2B
/// ...`, slot 1 `M2.1`), a lone diskette with its file (`S1   SAV   save.imd`), the first and the
/// last when the list is longer than `room`.
fn diskette_text(place: &str, held: &[HeldOnPanel], room: usize) -> String {
    let magazine = place.starts_with('M');
    let one = |d: &HeldOnPanel| {
        let volume = d.volume.as_deref().unwrap_or("unlabeled");
        if magazine { format!("{} {volume}", (d.position.max(1) - 1) % 10 + 1) } else { volume.to_string() }
    };
    let list = match held {
        [] => "empty".to_string(),
        [d] => format!("{}   {}", one(d), d.file.as_deref().unwrap_or("-")),
        _ => {
            let all = held.iter().map(one).collect::<Vec<_>>().join("  ");
            if all.chars().count() <= room { all } else { format!("{} ... {}   ({} diskettes)", one(&held[0]), one(&held[held.len() - 1]), held.len()) }
        }
    };
    format!("{place}   {list}")
}

fn row_room(keep: usize, parts: &[&str]) -> usize {
    let others: usize = parts.iter().map(|p| p.chars().count() + 3).sum();
    (keep + 20).saturating_sub(others).max(12)
}

/// `address:port` as a client names it.
fn endpoint(address: &str, port: u32) -> String {
    if address.contains(':') { format!("[{address}]:{port}") } else { format!("{address}:{port}") }
}

/// Each `address:port`, comma-separated.
fn endpoints(addresses: &[String], port: u32) -> String {
    addresses.iter().map(|a| endpoint(a, port)).collect::<Vec<_>>().join(", ")
}

/// The LAN fact as the consoles show it: `tap sol0   MAC 02:00:35:27:23:01   link up`.
pub fn lan_text(fact: &Fact, sep: &str) -> String {
    let Fact::Lan { tap, mac, up, failed, ended } = fact else { return String::new() };
    let mut link = format!("link {}", if *up { "up" } else { "DOWN" });
    if *failed {
        link.push_str(", adapter FAILED");
    }
    if *ended {
        link.push_str(", wire ENDED");
    }
    [tap.as_ref().map_or_else(|| "no wire".to_string(), |t| format!("tap {t}")), format!("MAC {}", mac.as_deref().unwrap_or("-")), link].join(sep)
}

/// Seconds as the console shows them: 42 s, 3m 07s, 2h 05m.
pub fn duration(sec: f64) -> String {
    let sec = sec.trunc() as i64;
    if sec < 60 {
        format!("{sec} s")
    } else if sec < 3600 {
        format!("{}m {:02}s", sec / 60, sec % 60)
    } else {
        format!("{}h {:02}m", sec / 3600, (sec % 3600) / 60)
    }
}

/// `41,871,424`.
pub fn commas(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i != 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// A path in `keep` characters: the file name, and as much of the directory as fits.
pub fn short(path: &str, keep: usize) -> String {
    let tail = |s: &str, n: usize| -> String {
        let len = s.chars().count();
        s.chars().skip(len.saturating_sub(n)).collect()
    };
    if path.chars().count() <= keep {
        return path.to_string();
    }
    let keep = keep.max(4);
    let base = path.rsplit('/').next().unwrap_or(path);
    if base.chars().count() + 4 >= keep {
        return format!("...{}", tail(base, keep - 3));
    }
    format!("...{}", tail(path, keep - 3))
}

// ---- the readout ------------------------------------------------------------------------------

/// What is on the glass: the display, the meters, the chassis.
#[derive(Clone, Debug)]
pub struct Readout {
    /// Function 11 as the readout shows it: `11   C6004031`.
    pub text: String,
    pub step: Option<u64>,
    /// Displays taken since the viewer joined.
    pub count: u64,
    pub poster: String,
    pub cls: String,
    /// Functions 12-19 the service processor was handed: `12 00000000  13 ...`.
    pub extra: String,
    pub status: String,
    pub live: bool,
    /// The wire ended.
    pub eof: bool,
    pub meters: Meters,
    pub machine: Facts,
}

impl Default for Readout {
    fn default() -> Self {
        Readout {
            text: "11   --------".to_string(),
            step: None,
            count: 0,
            poster: String::new(),
            cls: String::new(),
            extra: String::new(),
            status: "WAITING FOR EMULATOR".to_string(),
            live: false,
            eof: false,
            meters: Meters::default(),
            machine: Facts::default(),
        }
    }
}

/// What a wire line changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Applied {
    Nothing,
    Display,
    /// A chassis fact, by key.
    Fact(&'static str),
    Declaration,
    Sample,
}

impl Readout {
    /// One line of the wire, taken when the wall clock read `wall`.
    pub fn apply(&mut self, line: &str, wall: f64) -> Applied {
        if let Some(d) = parse_display(line) {
            self.show(&d);
            return Applied::Display;
        }
        if let Some(step) = parse_clear(line) {
            self.cleared(step);
            return Applied::Display;
        }
        if line.starts_with(PREFIX) {
            return match self.machine.apply(line) {
                Some(k) => {
                    // the processor's power is gone, and the display it drove with it
                    if k == "state" && self.machine.state() == Some("standby") {
                        self.dark();
                        // the machine is there, with no display to say so
                        self.status = "LIVE".to_string();
                        self.live = true;
                    }
                    Applied::Fact(k)
                }
                None => Applied::Nothing,
            };
        }
        if let Some(rest) = line.strip_prefix(HIGHS) {
            self.meters.take_highs(rest);
            return Applied::Declaration;
        }
        if let Some(m) = parse_declaration(line) {
            self.meters.declare(m);
            return Applied::Declaration;
        }
        if let Some((t, values)) = parse_sample(line) {
            self.meters.sample(t, &values, wall);
            return Applied::Sample;
        }
        Applied::Nothing
    }

    /// The display is dark: no code, no step, nothing posted.
    pub fn dark(&mut self) {
        self.text = String::new();
        self.step = None;
        self.count = 0;
        self.cls = String::new();
        self.poster = String::new();
        self.extra = String::new();
    }

    /// The service processor cleared its display at `step`: no code, nothing posted; the
    /// machine runs on.
    pub fn cleared(&mut self, step: u64) {
        self.text = String::new();
        self.step = Some(step);
        self.cls = String::new();
        self.poster = String::new();
        self.extra = String::new();
        self.status = "LIVE".to_string();
        self.live = true;
    }

    pub fn show(&mut self, d: &Display) {
        self.text = format!("11   {:08X}", d.words.get(&11).copied().unwrap_or(0));
        self.step = Some(d.step);
        self.count += 1;
        self.cls = d.cls.clone();
        self.poster = d.poster.split("__").next().unwrap_or("").to_string();
        self.extra = d.words.iter().filter(|(f, _)| **f != 11).map(|(f, w)| format!("{f} {w:08X}")).collect::<Vec<_>>().join("  ");
        self.status = "LIVE".to_string();
        self.live = true;
    }

    /// The wire ended.
    pub fn ended(&mut self) {
        self.status = "EMULATOR ENDED".to_string();
        self.eof = true;
        self.meters.ended();
        self.machine.ended = true;
    }

    /// `<machine> - 5250 console 127.0.0.1:<port>`, or `None` until the wire names the machine.
    pub fn title(&self) -> Option<String> {
        let Some(Fact::Machine { name, .. }) = self.machine.get("machine") else { return None };
        Some(match self.machine.get("console") {
            Some(Fact::Console { port: Some(p), addresses, terminal: true, .. }) => format!("{name} - console (telnet) {}", endpoints(addresses, *p)),
            Some(Fact::Console { port: Some(p), addresses, .. }) => format!("{name} - 5250 console {}", endpoints(addresses, *p)),
            _ => format!("{name} - no 5250 console"),
        })
    }

    /// Whether the machine takes a media request: the wire named its directory, it has not
    /// stopped, and the wire has not ended.
    pub fn can_change(&self) -> bool {
        self.machine.machine_dir().is_some() && self.machine.state() != Some("stopped") && !self.eof
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WIRE: &str = include_str!("../testdata/panel-wire.txt");
    const METER_SEQUENCE: &str = include_str!("../testdata/panel-meters.txt");

    #[test]
    fn a_display_line_is_its_step_its_words_and_its_poster() {
        let d = parse_display("PANEL| step 20662981   fn11 C6004100").unwrap();
        assert_eq!((d.step, d.words.get(&11).copied(), d.cls.as_str(), d.poster.as_str()), (20662981, Some(0xC600_4100), "", ""));
        let d = parse_display("PANEL| step 200        fn11 C6004031  (same)").unwrap();
        assert_eq!((d.step, d.cls.as_str()), (200, ""));
        let d = parse_display("PANEL| step 23157969   fn11 C500E201  hdr 000000 n=1  from 0x94edc4__x\n").unwrap();
        assert_eq!((d.cls.as_str(), d.poster.as_str()), ("hdr 000000 n=1", "0x94edc4__x"));
        let d = parse_display("PANEL| step 5 fn11 b1003040  fn12 00000001  fn13 0000ABCD").unwrap();
        assert_eq!(d.words.len(), 3);
        let mut r = Readout::default();
        r.show(&d);
        r.show(&d);
        assert_eq!((r.text.as_str(), r.extra.as_str(), r.count, r.status.as_str()), ("11   B1003040", "12 00000001  13 0000ABCD", 2, "LIVE"));
        assert_eq!(parse_display("PANEL| step 5 fn12 00000001"), None, "no function 11");
        assert_eq!(parse_display("PANEL| attach port open on 127.0.0.1:40123"), None);
        assert_eq!(parse_display("ACT| S 1.0 cpu:1"), None);
    }

    #[test]
    fn the_run_wire_reads_into_a_readout() {
        let mut r = Readout::default();
        let mut applied = Vec::new();
        for (i, line) in WIRE.lines().enumerate() {
            applied.push(r.apply(line, 1000.0 + i as f64 * 0.1));
        }
        assert_eq!(applied[0], Applied::Nothing, "ACT| fs is the feed's header, read by no viewer");
        assert_eq!(applied[1], Applied::Declaration);
        assert_eq!(applied.iter().filter(|a| **a == Applied::Display).count(), 1);
        assert_eq!(r.text, "11   C6004100");
        assert_eq!(r.step, Some(20662981));
        let m = &r.meters;
        assert_eq!(m.metrics.len(), 18);
        let bars: Vec<&str> = m.bars().iter().map(|b| b.key.as_str()).collect();
        assert_eq!(bars, ["cpu", "intr", "optb", "dasdb", "tapeb", "bus"]);
        let cells: Vec<&str> = m.cells().iter().map(|b| b.key.as_str()).collect();
        assert_eq!(cells, ["idle", "ext", "dec", "fault", "ipcf", "twxb", "twxp", "twxk", "oper"]);
        assert_eq!(m.metric("cpu").unwrap().scale, Some(32_000_000.0));
        assert_eq!(m.metric("optb").unwrap().scale, Some(1_048_580.0), "the wire's %g, as the window reads it");
        assert_eq!(m.blinker("dasdb"), "dasdo");
        assert!(m.rate["cpu"] > 300_000.0 && m.lit("cpu") >= 1, "{:?}", m.rate.get("cpu"));
        assert_eq!(r.title().as_deref(), Some("ansi-1 - 5250 console 127.0.0.1:2381"));
        let rows = r.machine.chassis_rows(44, 0.0);
        assert_eq!(r.machine.state(), Some("running"), "the head's, not a row");
        assert_eq!(
            shown(&rows),
            [
                "DIR|/srv/solstice/machines/building2/ansi-1|true",
                "CONSOLE|3477-FC   tn5250 127.0.0.1:2381   0 clients|false",
                // the image is in the machine's directory: the MACHINE row says where
                "DASD|6607-050   LOCKED|true",
                "OPTICAL|...lstice/media/originals/V4R5/I_BASE_01.iso   volume I_BASE_01|true",
                "TAPE|no cartridge|false",
            ]
        );
        assert_eq!(rows[2].units, [0], "the load source's lamp");
        assert!(rows.iter().filter(|r| r.label != "DASD").all(|r| r.units.is_empty()));
        assert!(r.can_change());
        r.ended();
        assert!(!r.can_change() && r.status == "EMULATOR ENDED" && r.meters.rate["cpu"] == 0.0);
    }

    /// The rows as `label|text|lit`.
    fn shown(rows: &[ChassisRow]) -> Vec<String> {
        rows.iter().map(|r| format!("{}|{}|{}", r.label, r.text, r.lit)).collect()
    }

    /// The guest's clock is a row of its own; the host's is a row directly below it, and only
    /// when the two differ by a second or more.
    #[test]
    fn the_guest_clock_is_a_row_and_the_hosts_is_below_it_only_when_they_differ() {
        assert_eq!(parse_fact("MACHINE| clock offset +555.000"), Some(("clock", Fact::Clock { offset: 555.0 })));
        assert_eq!(parse_fact("MACHINE| clock offset -0.500"), Some(("clock", Fact::Clock { offset: -0.5 })));
        assert_eq!(parse_fact("MACHINE| clock offset soon"), None, "malformed");
        assert_eq!(panel_feed::line_clock(555.0), "MACHINE| clock offset +555.000");
        let wall = 1_791_000_000.4; // some instant; the rows read the host's zone at it
        let at = |secs: f64| {
            let c = crate::sys::Civil::in_zone(secs as i64, Some(crate::sys::local_offset(wall as i64)));
            format!("{:04}-{:02}-{:02} {:02}:{:02}:{:02}", c.year, c.month, c.day, c.hour, c.minute, c.second)
        };
        let rows = |offset: f64| {
            let mut f = Facts::default();
            f.apply(&panel_feed::line_sp(Some("10-54321"), Some("150")));
            f.apply(&panel_feed::line_clock(offset));
            f.apply(&panel_feed::line_panel("manual", "A"));
            shown(&f.chassis_rows(44, wall))
        };
        let sp = "SP|serial 10-54321   model 150|true".to_string();
        let panel = "PANEL|keylock MANUAL   IPL type A|true".to_string();
        assert_eq!(rows(0.0), [sp.clone(), format!("CLOCK|{}|true", at(wall)), panel.clone()], "in step: the guest's clock alone");
        assert_eq!(rows(0.6), [sp.clone(), format!("CLOCK|{}|true", at(wall + 0.6)), panel.clone()], "within the second: alone");
        assert_eq!(
            rows(555.0),
            [sp.clone(), format!("CLOCK|{}|true", at(wall + 555.0)), format!("HOST|{}   guest +9 m 15 s|false", at(wall)), panel.clone()],
            "the host's clock on the row below"
        );
        assert_eq!(rows(-3723.0)[2], format!("HOST|{}   guest -1 h 02 m 03 s|false", at(wall)));
    }

    #[test]
    fn disk_units_in_one_directory_are_one_row_and_a_printer_is_its_own() {
        let mut f = Facts::default();
        let dir = "/srv/solstice/machines/pluginpanel-8disk";
        f.apply(&panel_feed::line_machine("pluginpanel-8disk", dir));
        f.apply(&panel_feed::line_dasd(Some(&format!("{dir}/storage/dasd0.img")), true, Some("6718-050"), 0));
        for n in 1..8 {
            f.apply(&panel_feed::line_dasd(Some(&format!("{dir}/storage/dasd{n}.img")), true, Some("6718-050"), n));
        }
        f.apply(&panel_feed::line_dasd(Some("/masters/v4r4 lic.img"), false, Some("6607-050"), 8));
        f.apply(&panel_feed::line_printer("3.0", "3812-1", true, 3, 2264, &format!("{dir}/printers/3.0")));
        f.apply(&panel_feed::line_printer("4.0", "3812-1", false, 0, 0, "/srv/print here/4.0"));
        let rows = f.chassis_rows(44, 0.0);
        assert_eq!(
            shown(&rows),
            [
                "DIR|/srv/solstice/machines/pluginpanel-8disk|true",
                // the machine's units: no directory, a lamp each; a unit elsewhere keeps its path
                "DASD|6718-050 x8   LOCKED|true",
                "DASD|6607-050   /masters/v4r4 lic.img   free|false",
                "PRINTER|3.0   3812-1   ...lstice/machines/pluginpanel-8disk/printers/3.0|true",
                "PRINTER|4.0   3812-1   /srv/print here/4.0|false",
            ]
        );
        assert_eq!(rows[1].units, (0..8).collect::<Vec<usize>>());
        assert_eq!(rows[2].units, [8]);
        // the jobs and pages are the printers' together, for their bar
        assert_eq!(f.printed(), Some((3, 2264)));
        // a printer's line is its own slot, and the counts change it
        assert_eq!(f.apply(&panel_feed::line_printer("3.0", "3812-1", true, 3, 2265, &format!("{dir}/printers/3.0"))), Some("printer"));
        assert_eq!(f.printers().len(), 2);
        assert_eq!(f.apply("MACHINE| printer 3.0 3812-1 bound jobs x pages 1 output /p"), None, "malformed");
    }

    #[test]
    fn the_facts_read_as_wire_py_formats_them() {
        let mut f = Facts::default();
        for line in [
            "MACHINE| machine my_run /x/my dir",
            "MACHINE| state stopped 41871424 125.4",
            "MACHINE| console port none clients 0",
            "MACHINE| dasd none free",
            "MACHINE| dasd /d/dasd1.img free unit 6607-050 n 1",
            "MACHINE| dasd /d/my disk.img locked unit 6607-050 n 2",
            "MACHINE| optical none volume -",
            "MACHINE| tape /t/save.tap volume SAV001",
            "MACHINE| lan sol0 mac 02:00:35:27:23:01 link down adapter failed",
            "MACHINE| sp serial 10-0DEM0 model 150",
        ] {
            assert!(f.apply(line).is_some(), "{line}");
        }
        assert_eq!(f.apply("MACHINE| sp serial 10-0DEM0 model 150"), None, "unchanged");
        assert_eq!(f.apply("MACHINE| console port 2323 clients 1 station 3477-FC address 0.0.0.0"), Some("console"));
        assert_eq!(f.apply("MACHINE| console port 2323 clients x"), None, "malformed");
        assert_eq!(f.apply("MACHINE| bogus 1"), None);
        assert_eq!(f.machine_dir(), Some("/x/my dir"));
        let text = shown(&f.chassis_rows(44, 0.0));
        assert_eq!(
            text,
            [
                "DIR|/x/my dir|true",
                "CONSOLE|3477-FC   tn5250 0.0.0.0:2323   1 client|true",
                "DASD|none (in memory)   free|false",
                "DASD|6607-050 x2   /d   LOCKED 1 of 2|true",
                "OPTICAL|no media|false",
                "TAPE|/t/save.tap   volume SAV001|true",
                "LAN|tap sol0   MAC 02:00:35:27:23:01   link DOWN, adapter FAILED|false",
                "SP|serial 10-0DEM0   model 150|true",
            ]
        );
        assert_eq!(duration(3725.0), "1h 02m");
        assert_eq!(commas(999), "999");
        assert_eq!(commas(1_000), "1,000");
    }

    /// A System/38's diskette drive: a row for each magazine and I/O slot, in that order; a
    /// magazine's diskettes by their slot in it; a lone diskette with its file, a full magazine
    /// first to last when its list is long.
    #[test]
    fn each_diskette_place_has_its_row() {
        let mut f = Facts::default();
        let m1: String = (1..=10).map(|n| format!(" {n} SLV1{} {n:02}-SLV1{}.imd", (b'A' + n as u8 - 1) as char, (b'A' + n as u8 - 1) as char)).collect();
        for line in [
            format!("MACHINE| diskette M1{m1}"),
            "MACHINE| diskette M2 13 SLV2C SLV2C.imd".to_string(),
            "MACHINE| diskette S1 21 - blank.imd".to_string(),
            "MACHINE| diskette S3 23 SAV save.imd".to_string(),
        ] {
            assert!(f.apply(&line).is_some(), "{line}");
        }
        assert_eq!(f.apply("MACHINE| diskette S2 22 SAV"), None, "malformed: a diskette is three words");
        assert_eq!(
            shown(&f.chassis_rows(44, 0.0)),
            [
                "DISKETTE|M1   1 SLV1A ... 10 SLV1J   (10 diskettes)|true",
                "DISKETTE|M2   3 SLV2C   SLV2C.imd|true",
                "DISKETTE|S1   unlabeled   blank.imd|true",
                "DISKETTE|S3   SAV   save.imd|true",
            ]
        );
    }

    #[test]
    fn the_numbers_are_the_windows() {
        let m = |unit: &str| parse_declaration(&format!("ACT| M a counter {unit} - g - A")).unwrap();
        let mut n = 0;
        for line in METER_SEQUENCE.lines().filter_map(|l| l.strip_prefix("# fmt ")) {
            let (head, want) = line.split_once(' ').unwrap();
            let v: f64 = head.parse().unwrap();
            let got = format!(
                "instr={} bytes={} ops={} total={}",
                fmt_value(&m("instructions"), v),
                fmt_value(&m("bytes"), v),
                fmt_value(&m("ops"), v),
                fmt_total(v)
            );
            assert_eq!(got, want, "{v}");
            n += 1;
        }
        assert_eq!(n, 11);
        assert_eq!(fmt_value(&parse_declaration("ACT| M oper gauge waiting - console - OPERATOR").unwrap(), 1.0), "WAITING");
        assert_eq!(fmt_value(&parse_declaration("ACT| M ipcf gauge connections - bus - IPCF").unwrap(), 2.5), "2.5");
        assert_eq!(short("/srv/solstice/machines/building2/ansi-1/dasd0.img", 20), ".../ansi-1/dasd0.img");
        assert_eq!(short("/a/abcdefghijklmnop.iso", 20), "...defghijklmnop.iso");
        assert_eq!(short("/a/b/c", 20), "/a/b/c");
    }

    /// The machine says the highest each bar has read on the run, and a viewer that joins late
    /// draws lamp 10 there; and when the processor's power goes the display goes dark.
    /// The service processor's clear reaches a viewer as a display of nothing: the code goes,
    /// the step is the clear's, and the machine is still live.
    #[test]
    fn a_cleared_display_is_blank_and_the_machine_live() {
        assert_eq!(parse_clear("PANEL| step 150        clear"), Some(150));
        assert_eq!(parse_clear("  0.5  PANEL| step 7 clear\n"), Some(7));
        assert_eq!(parse_clear("PANEL| step 150        fn11 C6004031"), None);
        assert_eq!(parse_clear("PANEL| step clear"), None);
        let mut r = Readout::default();
        r.apply("PANEL| step 100   fn11 C6004031", 1000.0);
        assert_eq!(r.apply("PANEL| step 150        clear", 1000.5), Applied::Display);
        assert_eq!((r.text.as_str(), r.step, r.live), ("", Some(150), true));
        r.apply("PANEL| step 200   fn11 C6004031", 1001.0);
        assert_eq!(r.text, "11   C6004031");
    }

    /// The head's facts: the run's program, the power lamp (steady with the processor powered,
    /// a brief flash every two seconds in standby, dark once stopped) and whether the control
    /// panel's power off would be taken.
    #[test]
    fn the_head_shows_the_program_and_the_power() {
        let mut r = Readout::default();
        assert_eq!((r.machine.version(), r.machine.power_lamp(0.0)), (None, None), "nothing said yet");
        r.apply("MACHINE| version solstice 0.2.1 e42af4ac12bf (panel-display) release, built 2026-10-06T04:37Z, rustc 1.98.1 (48a229cea 2026-09-01)", 1.0);
        assert_eq!(r.machine.version(), Some(("solstice 0.2.1 e42af4ac12bf", Some("built 2026-10-06T04:37Z"))));
        r.apply("MACHINE| state standby 0 3.0", 1.0);
        assert_eq!([0.1, 0.3, 2.1, 3.9].map(|t| r.machine.power_lamp(1000.0 + t)), [Some(true), Some(false), Some(true), Some(false)]);
        assert_eq!(r.machine.power_off_refused(), Some("the processor has no power"));
        r.apply("MACHINE| state running 5 1.0", 1.0);
        r.apply("MACHINE| panel keylock normal ipl B", 1.0);
        assert_eq!(r.machine.power_lamp(1000.3), Some(true));
        assert_eq!(r.machine.power_off_refused(), Some("the keylock is in normal, not manual -- turn it to manual first"));
        r.apply("MACHINE| panel keylock manual ipl B", 1.0);
        assert_eq!(r.machine.power_off_refused(), None);
        // a System/38's panel has no keylock: what a run's panel line says of one does not hold it
        r.apply("MACHINE| panel keylock normal ipl B", 1.0);
        r.apply("MACHINE| s38 switches 5 2 maintenance off power on checks - indicator 0000 manual off run on io off", 1.0);
        assert_eq!(r.machine.power_off_refused(), None);
        r.apply("MACHINE| state stopped 9 1.0", 1.0);
        assert_eq!(r.machine.power_lamp(1000.0), Some(false));
    }

    #[test]
    fn the_runs_highs_are_the_machines_and_standby_darkens_the_display() {
        let mut r = Readout::default();
        r.apply("ACT| M cpu counter instructions 3.2e+07 machine - PROCESSOR", 1000.0);
        assert_eq!(r.meters.full_scale("cpu"), Some(32_000_000.0), "the declared scale until it reads anything");
        assert_eq!(r.apply("ACT| H cpu:77200000", 1000.0), Applied::Declaration);
        assert_eq!(r.meters.full_scale("cpu"), Some(77_200_000.0));
        r.meters.high.insert("cpu".into(), 5.0);
        assert_eq!(r.meters.highs_line(), "ACT| H cpu:5");
        r.apply("PANEL| step 20662981   fn11 C6004100", 1000.0);
        assert_eq!((r.text.as_str(), r.step, r.count), ("11   C6004100", Some(20662981), 1));
        r.apply("MACHINE| state running 5 1.0", 1001.0);
        assert_eq!(r.text, "11   C6004100", "a running machine keeps its display");
        r.apply("MACHINE| state standby 0 2.0", 1002.0);
        assert_eq!((r.text.as_str(), r.step, r.count), ("", None, 0), "no power, no display");
    }

    /// A reference model of the meters was fed a sequence once (declarations, samples, the
    /// animation between them, a quiet spell, a restarted feed, the end) and every bar's lamps,
    /// peak, rate, level and blink recorded after each step (`testdata/panel-meters.txt`): these
    /// meters, fed the same, agree.
    #[test]
    fn the_meters_agree_with_the_windows_on_the_same_samples() {
        let mut m = Meters::default();
        for d in [
            "ACT| M cpu counter instructions 3.2e+07 machine - PROCESSOR",
            "ACT| M intr counter interrupts 4000 machine - INTERRUPTS",
            "ACT| M fault counter faults - machine - FAULTS",
            "ACT| M bus counter op-ends 64 bus - BUS",
            "ACT| M ipcf gauge connections - bus - IPCF",
            "ACT| M oper gauge waiting - console - OPERATOR",
            "ACT| M optb counter bytes 1.04858e+06 storage - OPTICAL",
            "ACT| M opto counter ops - storage optb OPTICAL OPS",
            "ACT| M dasdb counter bytes 2.09715e+06 storage - DASD",
            "ACT| M dasdo counter ops - storage dasdb DASD OPS",
        ] {
            m.declare(parse_declaration(d).unwrap());
        }
        // the sequence was taken against the declared full scales
        m.declared_scales = true;
        let keys = ["cpu", "intr", "bus", "optb", "dasdb"];
        let mut steps = 0;
        for row in METER_SEQUENCE.lines().filter(|l| !l.starts_with('#')) {
            let (what, want) = row.split_once(" | ").unwrap();
            let now = if let Some(line) = what.strip_prefix("S ") {
                let (t, values) = parse_sample(line).unwrap();
                m.sample(t, &values, 1000.0 + t);
                m.t
            } else if let Some(at) = what.strip_prefix("A ") {
                let now: f64 = at.parse().unwrap();
                assert!((m.clock(1000.0 + now) - now).abs() < 1e-9, "the clock runs on from the last sample");
                m.animate(now);
                now
            } else {
                m.ended();
                m.t
            };
            for (key, bar) in keys.iter().zip(want.split(" ; ")) {
                let f: Vec<f64> = bar.split_whitespace().map(|x| x.parse().unwrap()).collect();
                let got = [m.lit(key) as f64, m.peak_led(key) as f64, m.shown(key), m.level[*key], if m.lamp(key, now) { 1.0 } else { 0.0 }, m.peak[*key]];
                for (i, (g, w)) in got.iter().zip(&f).enumerate() {
                    let tol = if i == 2 { 1e-6 * w.abs().max(1.0) } else { 1e-6 };
                    assert!((g - w).abs() <= tol, "row {what:?} bar {key} field {i}: got {g}, the window {w}");
                }
            }
            steps += 1;
        }
        assert_eq!(steps, 71);
        let said = |prefix: &str| METER_SEQUENCE.lines().filter_map(|l| l.strip_prefix(prefix)).map(str::to_string).collect::<Vec<_>>();
        let bars: Vec<&str> = m.bars().iter().map(|b| b.key.as_str()).collect();
        assert_eq!(said("# bars order: "), [bars.join(" ")]);
        let fs: Vec<String> = m.bars().iter().map(|b| format!("{} {}", b.key, fmt_value(b, b.scale.unwrap()))).collect();
        assert_eq!(said("# fs "), fs);
        let cells: Vec<String> = m
            .cells()
            .iter()
            .map(|c| {
                let v = m.value.get(&c.key).copied().unwrap_or(0.0);
                format!("{}={}", c.key, if c.kind == Kind::Gauge { fmt_value(c, v) } else { fmt_total(v) })
            })
            .collect();
        assert_eq!(said("# cells: "), [cells.join(" ")]);
    }
}
