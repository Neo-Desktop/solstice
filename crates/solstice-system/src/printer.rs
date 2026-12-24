//! A twinax printer station: the print data the system sends a printer LU, one text file per
//! job.
//!
//! The system writes a printer the SNA Character String (SCS) data stream, on the printer's
//! LU-LU session, in chains the workstation controller answers as they ask
//! (`solstice_iop::workstation`); a spooled file's print data is one chain, however long.  The
//! printer keeps what arrives as jobs: a job begins with the first data after the last one
//! ended, and ends where the system marks its end; each job becomes one text file in the
//! station's output folder, named by a sequence number that continues across runs
//! (`000001.txt`, `000002.txt`, ...).  The raw SCS of a job is kept beside it (`000001.scs`).
//!
//! The text is the page as a line printer would put it on paper: SCS new line, line feed and
//! carriage return; form feed as a form feed character between pages; horizontal and vertical
//! tabs; absolute and relative print positions; the Set commands (`2B` class, length) skipped by
//! their length; transparent data taken as characters.  Characters are EBCDIC code page 037.

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};

use solstice_formats::ebcdic;

// SCS control codes (the 5250 Functions Reference, GA21-9247-2: the 5225 and 5256 printers' SCS).
const NL: u8 = 0x15;
const LF: u8 = 0x25;
const CR: u8 = 0x0D;
const FF: u8 = 0x0C;
const HT: u8 = 0x05;
const VT: u8 = 0x0B;
const BS: u8 = 0x16;
const BEL: u8 = 0x2F;
const SUB: u8 = 0x3F;
const IRS: u8 = 0x1E;
const IFS: u8 = 0x1C;
const ENP: u8 = 0x14;
const INP: u8 = 0x24;
const CSP: u8 = 0x2B;
const PP: u8 = 0x34;
const TRN: u8 = 0x35;
const AHPP: u8 = 0xC0;
const RHPP: u8 = 0xC8;
const AVPP: u8 = 0xC4;
const RVPP: u8 = 0x4C;
const TAB: usize = 8;

/// A code the renderer does not put on paper: a control code, or a print-position command's
/// kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Unrendered {
    Code(u8),
    Position(u8),
}

impl Unrendered {
    /// The code as the trace names it.
    pub fn shown(self) -> String {
        match self {
            Unrendered::Code(c) => c.to_string(),
            Unrendered::Position(kind) => format!("({PP}, {kind})"),
        }
    }
}

/// `text` without the white space at its end.
fn rstrip(text: &str) -> &str {
    text.trim_end_matches(|c: char| c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c))
}

/// One page as text: each line without its trailing blanks, the page without its trailing
/// empty lines.
fn page_text(page: &[Vec<char>]) -> String {
    let mut lines: Vec<String> = page.iter().map(|r| rstrip(&r.iter().collect::<String>()).to_string()).collect();
    while lines.last().is_some_and(|l| l.is_empty()) {
        lines.pop();
    }
    lines.join("\n")
}

/// SCS rendered as plain text, a page at a time.  Feed it bytes, read [`ScsText::text`].
#[derive(Clone, Debug)]
pub struct ScsText {
    /// Each page: its lines, each its characters.
    pages: Vec<Vec<Vec<char>>>,
    line: usize,
    col: usize,
    /// The codes not rendered, and how often each came.
    pub unknown: BTreeMap<Unrendered, u64>,
    /// A command cut by the end of what was fed, kept for the next feed.
    rest: Vec<u8>,
}

impl Default for ScsText {
    fn default() -> Self {
        ScsText { pages: vec![Vec::new()], line: 0, col: 0, unknown: BTreeMap::new(), rest: Vec::new() }
    }
}

impl ScsText {
    pub fn new() -> Self {
        ScsText::default()
    }

    // -- the page ------------------------------------------------------------------------

    fn row(&mut self) -> &mut Vec<char> {
        let line = self.line;
        let page = self.pages.last_mut().expect("a page");
        while page.len() <= line {
            page.push(Vec::new());
        }
        &mut page[line]
    }

    fn put(&mut self, ch: char) {
        let col = self.col;
        let row = self.row();
        while row.len() < col {
            row.push(' ');
        }
        if col < row.len() {
            // overprint keeps what is not blank
            if row[col] == ' ' {
                row[col] = ch;
            }
        } else {
            row.push(ch);
        }
        self.col += 1;
    }

    fn newline(&mut self, n: usize) {
        self.row();
        self.line += n;
        self.col = 0;
    }

    fn page(&mut self) {
        // a form feed before anything of the job is printed leaves the form where it is: the
        // job begins on a new form either way (the writer's feed after an alignment line, a
        // file that starts with one)
        if self.pages.len() == 1 && self.pages[0].iter().all(Vec::is_empty) {
            self.line = 0;
            self.col = 0;
            return;
        }
        self.pages.push(Vec::new());
        self.line = 0;
        self.col = 0;
    }

    // -- the stream ----------------------------------------------------------------------

    pub fn feed(&mut self, data: &[u8]) {
        let mut b = std::mem::take(&mut self.rest);
        b.extend_from_slice(data);
        let n = b.len();
        let mut i = 0;
        while i < n {
            let c = b[i];
            match c {
                0x40..=0xFF => {
                    self.put(ebcdic::cp037_char(c));
                    i += 1;
                }
                NL | LF | IRS | VT => {
                    self.newline(1);
                    i += 1;
                }
                CR => {
                    self.col = 0;
                    i += 1;
                }
                FF => {
                    self.page();
                    i += 1;
                }
                HT => {
                    self.col = (self.col / TAB + 1) * TAB;
                    i += 1;
                }
                BS => {
                    self.col = self.col.saturating_sub(1);
                    i += 1;
                }
                SUB => {
                    self.put('?');
                    i += 1;
                }
                // 2B class LL ...: LL counts itself
                CSP => {
                    if i + 2 >= n {
                        self.rest = b[i..].to_vec();
                        return;
                    }
                    let ll = (b[i + 2] as usize).max(1);
                    if i + 2 + ll > n {
                        self.rest = b[i..].to_vec();
                        return;
                    }
                    i += 2 + ll;
                }
                // 34 type value
                PP => {
                    if i + 2 >= n {
                        self.rest = b[i..].to_vec();
                        return;
                    }
                    let (kind, v) = (b[i + 1], b[i + 2] as usize);
                    match kind {
                        AHPP => self.col = v.saturating_sub(1),
                        RHPP => self.col += v,
                        AVPP => {
                            if v < self.line + 1 {
                                self.page();
                            }
                            self.line = v.saturating_sub(1);
                            self.col = 0;
                        }
                        RVPP => self.newline(v),
                        _ => *self.unknown.entry(Unrendered::Position(kind)).or_insert(0) += 1,
                    }
                    i += 3;
                }
                // 35 LL data: LL bytes taken as they are
                TRN => {
                    if i + 1 >= n {
                        self.rest = b[i..].to_vec();
                        return;
                    }
                    let ll = b[i + 1] as usize;
                    if i + 2 + ll > n {
                        self.rest = b[i..].to_vec();
                        return;
                    }
                    for x in &b[i + 2..i + 2 + ll] {
                        self.put(if *x >= 0x40 { ebcdic::cp037_char(*x) } else { ' ' });
                    }
                    i += 2 + ll;
                }
                // BEL, ENP, INP, IFS and the rest: no mark
                _ => {
                    if !matches!(c, BEL | ENP | INP | IFS | 0x00) {
                        *self.unknown.entry(Unrendered::Code(c)).or_insert(0) += 1;
                    }
                    i += 1;
                }
            }
        }
    }

    /// The pages as text: each line without its trailing blanks, each page without its trailing
    /// empty lines, a form feed between pages.
    pub fn text(&self) -> String {
        let mut pages: Vec<String> = self.pages.iter().map(|p| page_text(p)).collect();
        while pages.len() > 1 && pages.last().is_some_and(|p| p.is_empty()) {
            pages.pop();
        }
        format!("{}\n", pages.join("\n\u{c}"))
    }

    /// The pages complete: all but the one being printed.  Nothing changes them again.
    pub fn complete_pages(&self) -> usize {
        self.pages.len() - 1
    }

    /// Complete pages `from..to` as [`ScsText::text`] puts them, each with the form feed that
    /// ends it: what follows the first `from` of them in the text.
    pub fn pages_text(&self, from: usize, to: usize) -> String {
        self.pages[from..to].iter().map(|p| page_text(p) + "\n\u{c}").collect()
    }

    /// The pages from page `from` on as [`ScsText::text`] puts them: what follows the first
    /// `from` complete pages ([`ScsText::pages_text`]) in the text; empty when nothing is on
    /// them.
    pub fn text_from(&self, from: usize) -> String {
        let mut pages: Vec<String> = self.pages[from.min(self.pages.len())..].iter().map(|p| page_text(p)).collect();
        while pages.last().is_some_and(|p| p.is_empty()) {
            pages.pop();
        }
        if pages.is_empty() {
            return String::new();
        }
        format!("{}\n", pages.join("\n\u{c}"))
    }

    /// The pages something was printed on, one at least.
    pub fn page_count(&self) -> usize {
        self.printed_pages().max(1)
    }

    /// The pages something was printed on, none before the first character.
    pub fn printed_pages(&self) -> usize {
        self.pages.iter().filter(|p| p.iter().any(|line| !line.is_empty())).count()
    }
}

/// The number the next job in `folder` takes: one past the highest `NNNNNN.txt` there.
pub fn next_number(folder: &Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(folder) else { return 1 };
    entries
        .filter_map(|e| e.ok()?.file_name().into_string().ok())
        .filter_map(|name| {
            let digits = name.strip_suffix(".txt")?;
            (digits.len() == 6 && digits.bytes().all(|c| c.is_ascii_digit())).then(|| digits.parse::<u64>().ok())?
        })
        .max()
        .map_or(1, |n| n + 1)
}

/// Whether a chain puts anything on paper (a character, not only controls and Set commands).
pub fn prints(chain: &[u8]) -> bool {
    let mut t = ScsText::new();
    t.feed(chain);
    !rstrip(&t.text()).trim_start().is_empty()
}

/// What a printer took and put on paper: cumulative counts, for the front panel's meters.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Tally {
    /// The SCS the system wrote, in bytes.
    pub bytes: u64,
    /// The writes the controller took.
    pub writes: u64,
    /// The jobs begun.
    pub jobs: u64,
    /// The pages something was printed on.
    pub pages: u64,
}

impl std::ops::Add for Tally {
    type Output = Tally;
    fn add(self, o: Tally) -> Tally {
        Tally { bytes: self.bytes + o.bytes, writes: self.writes + o.writes, jobs: self.jobs + o.jobs, pages: self.pages + o.pages }
    }
}

impl std::ops::AddAssign for Tally {
    fn add_assign(&mut self, o: Tally) {
        *self = *self + o;
    }
}

impl std::iter::Sum for Tally {
    fn sum<I: Iterator<Item = Tally>>(it: I) -> Tally {
        it.fold(Tally::default(), |a, t| a + t)
    }
}

/// Where a printer says what it does: the operator log and the trace.
pub trait PrinterLog {
    fn event(&mut self, kind: &str, text: &str);
    fn say(&mut self, line: &str);
}

/// A job in progress: its number, its text so far, its raw SCS.
struct Job {
    number: u64,
    scs: ScsText,
    raw: Vec<u8>,
}

/// One printer station: `name` its twinax address ("3.0"), `folder` where its jobs go.
///
/// A job is one spooled file, and the system sends a spooled file as one SNA chain of many
/// writes: it begins with a write that opens a chain and does not end it, and ends with the
/// chain's last write (a one-byte element).  The chains of one write before it (the page set-up,
/// when it changes) are held and are the next job's; a chain of one write that prints is a job
/// of its own.  So a job starts and ends with its chain, whatever SCS it carries and whatever the
/// release or the printer.  A job is on disk as it prints: each page is added to its text file
/// once the next one begins; the text whole and the raw SCS beside it are written when it ends.
pub struct Printer {
    pub name: String,
    pub device: String,
    pub folder: PathBuf,
    /// The job in progress: present while its chain is being received.
    job: Option<Job>,
    /// Chains of one write that print nothing, held for the next job.
    held: Vec<Vec<u8>>,
    /// The jobs ended, kept in the state across a resume; `tally` counts the jobs begun since
    /// the printer was made, for the front panel.
    pub jobs: u64,
    /// What this printer has taken and printed since it was made (not part of the state).
    pub tally: Tally,
    /// A writer holds the printer: its LU-LU session is bound (not part of the state; the
    /// session's events say it).
    pub bound: bool,
    /// The pages of the job in progress already in `tally`.
    counted: u64,
    /// The complete pages of the job in progress its text file holds and nothing more; 0 when
    /// the file was last written whole (or not yet).
    on_disk: usize,
}

impl Printer {
    pub fn new(name: &str, device: &str, folder: &Path) -> Printer {
        Printer {
            name: name.to_string(),
            device: device.to_string(),
            folder: folder.to_path_buf(),
            job: None,
            held: Vec::new(),
            jobs: 0,
            tally: Tally::default(),
            bound: false,
            counted: 0,
            on_disk: 0,
        }
    }

    // -- the jobs --------------------------------------------------------------------------

    /// The number the next job takes: one past the highest `NNNNNN.txt` in the folder.
    pub fn next_number(&self) -> u64 {
        next_number(&self.folder)
    }

    fn path(&self, n: u64, ext: &str) -> PathBuf {
        self.folder.join(format!("{n:06}.{ext}"))
    }

    fn begin(&mut self, log: &mut dyn PrinterLog) -> io::Result<()> {
        std::fs::create_dir_all(&self.folder)?;
        let n = self.next_number();
        // the number is this job's from now on
        std::fs::write(self.path(n, "txt"), "")?;
        self.job = Some(Job { number: n, scs: ScsText::new(), raw: Vec::new() });
        self.tally.jobs += 1;
        self.counted = 0;
        self.on_disk = 0;
        log.event(
            "PRINTER",
            &format!("Station {}: print job {n:06} started ({}).", self.name, self.path(n, "txt").display()),
        );
        Ok(())
    }

    /// Give the held chains, then `ru`, to the job in progress.
    fn feed(&mut self, ru: &[u8]) {
        let held = std::mem::take(&mut self.held);
        if let Some(job) = &mut self.job {
            for c in held.iter().map(Vec::as_slice).chain([ru]) {
                job.scs.feed(c);
                job.raw.extend_from_slice(c);
            }
            let pages = job.scs.printed_pages() as u64;
            self.tally.pages += pages.saturating_sub(self.counted);
            self.counted = pages;
        }
    }

    /// The job's pages completed since its text file was last written, added to it; after a
    /// whole write, the file is begun again from its complete pages.
    fn add_pages(&mut self) -> io::Result<()> {
        let Some(job) = &self.job else { return Ok(()) };
        let done = job.scs.complete_pages();
        if done <= self.on_disk {
            return Ok(());
        }
        let (path, text) = (self.path(job.number, "txt"), job.scs.pages_text(self.on_disk, done));
        let mut file = if self.on_disk == 0 { std::fs::File::create(path)? } else { std::fs::OpenOptions::new().append(true).open(path)? };
        io::Write::write_all(&mut file, text.as_bytes())?;
        self.on_disk = done;
        Ok(())
    }

    /// End the job in progress.  The path of its text, when there was one.
    fn end(&mut self, why: &str, log: &mut dyn PrinterLog) -> io::Result<Option<PathBuf>> {
        let Some(job) = self.job.take() else { return Ok(None) };
        let n = job.number;
        std::fs::write(self.path(n, "txt"), job.scs.text())?;
        std::fs::write(self.path(n, "scs"), &job.raw)?;
        self.jobs += 1;
        log.event(
            "PRINTER",
            &format!(
                "Station {}: print job {n:06} ended -- {} page(s), {} byte(s) of SCS ({why}).",
                self.name,
                job.scs.page_count(),
                job.raw.len()
            ),
        );
        if !job.scs.unknown.is_empty() {
            let mut codes: Vec<(String, u64)> = job.scs.unknown.iter().map(|(k, v)| (k.shown(), *v)).collect();
            codes.sort();
            let codes: Vec<String> = codes.iter().map(|(k, v)| format!("{k} x{v}")).collect();
            log.say(&format!("PRINTER {}| job {n:06}: SCS codes not rendered: {}", self.name, codes.join(", ")));
        }
        Ok(Some(self.path(n, "txt")))
    }

    // -- the data --------------------------------------------------------------------------

    /// One write the controller took for this printer: TH (2), RH (3), the SCS.
    pub fn write(&mut self, frame: &[u8], log: &mut dyn PrinterLog) -> io::Result<()> {
        let Some(rh) = frame.get(2..5) else { return Ok(()) };
        let ru = &frame[5..];
        let (bc, ec) = (rh[0] & 0x02 != 0, rh[0] & 0x01 != 0);
        self.tally.bytes += ru.len() as u64;
        self.tally.writes += 1;
        log.say(&format!(
            "PRINTER {}| RH {:02x} {:02x} {:02x}, {} byte(s){}",
            self.name,
            rh[0],
            rh[1],
            rh[2],
            ru.len(),
            if ec { ", end of chain" } else { "" }
        ));
        self.chain_piece(bc, ec, ru, log)
    }

    /// Print data of a chain: `bc` it begins the chain, `ec` it ends it.
    fn chain_piece(&mut self, bc: bool, ec: bool, ru: &[u8], log: &mut dyn PrinterLog) -> io::Result<()> {
        if bc {
            // a chain begins: one left open before it is over
            self.end("the next chain began", log)?;
            if ec && !prints(ru) {
                self.held.push(ru.to_vec());
                return Ok(());
            }
            self.begin(log)?;
        } else if self.job.is_none() {
            // a chain whose beginning this printer did not see: a resumed run's, or the System/38
            // printer session's, which is one open chain
            self.begin(log)?;
        }
        self.feed(ru);
        if ec {
            return self.end("its chain ended", log).map(drop);
        }
        self.add_pages()
    }

    /// The printer's session ended (or the run did, `why` says which): the job in progress is
    /// complete.
    pub fn close(&mut self, why: &str, log: &mut dyn PrinterLog) -> io::Result<Option<PathBuf>> {
        // an alignment line whose file never came: the line is a job of its own after all
        if self.job.is_none() {
            if let Some(line) = self.held.iter().position(|c| prints(c)) {
                let held: Vec<Vec<u8>> = self.held.drain(..=line).collect();
                self.begin(log)?;
                for c in &held {
                    self.feed(c);
                }
            }
        }
        self.held.clear();
        self.end(why, log)
    }
}


// -- the state file (`solstice_formats::state`)
impl solstice_formats::state::State for Unrendered {
    fn put(&self, w: &mut solstice_formats::state::Writer) {
        match *self {
            Unrendered::Code(b) => {
                w.u8(0);
                w.u8(b);
            }
            Unrendered::Position(b) => {
                w.u8(1);
                w.u8(b);
            }
        }
    }
    fn get(r: &mut solstice_formats::state::Reader) -> Result<Self, solstice_formats::state::StateError> {
        Ok(match r.u8()? {
            0 => Unrendered::Code(r.u8()?),
            1 => Unrendered::Position(r.u8()?),
            _ => return Err(r.error("not an unrendered code")),
        })
    }
}

solstice_formats::state_struct!(ScsText { pages, line, col, unknown, rest });
solstice_formats::state_struct!(Job { number, scs, raw });

impl Printer {
    /// The job being printed, what is held, the jobs counted.  An empty byte string stands
    /// where an earlier printer kept a chain being assembled, so states keep their layout.
    pub fn save_state(&self, w: &mut solstice_formats::state::Writer) {
        w.put(&self.job);
        w.put(&Vec::<u8>::new());
        w.put(&self.held);
        w.u64(self.jobs);
    }

    pub fn load_state(&mut self, r: &mut solstice_formats::state::Reader) -> Result<(), solstice_formats::state::StateError> {
        self.job = r.get()?;
        let _assembled: Vec<u8> = r.get()?;
        self.held = r.get()?;
        self.jobs = r.u64()?;
        // the job's pages printed before the state was taken are not this printer's to count;
        // its file is begun again from them
        self.counted = self.job.as_ref().map_or(0, |j| j.scs.printed_pages() as u64);
        self.on_disk = 0;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn e(text: &str) -> Vec<u8> {
        ebcdic::cp037_encode(text).unwrap()
    }

    fn scs(parts: &[&[u8]]) -> Vec<u8> {
        parts.concat()
    }

    fn rendered(data: &[u8]) -> String {
        let mut t = ScsText::new();
        t.feed(data);
        t.text()
    }

    #[test]
    fn lines_pages_and_tabs_land_where_a_printer_puts_them() {
        assert_eq!(rendered(&scs(&[&e("ONE"), &[NL], &e("TWO"), &[CR, LF], &e("THREE")])), "ONE\nTWO\nTHREE\n");
        assert_eq!(rendered(&scs(&[&e("A"), &[HT], &e("B"), &[HT, HT], &e("C")])), "A       B               C\n");
        assert_eq!(rendered(&scs(&[&e("PAGE 1"), &[FF], &e("PAGE 2"), &[NL, NL]])), "PAGE 1\n\u{c}PAGE 2\n");
        // a line feed keeps no column of its own: the next line starts at the margin
        assert_eq!(rendered(&scs(&[&e("AB"), &[LF], &e("C")])), "AB\nC\n");
        assert_eq!(rendered(&scs(&[&e("AB"), &[VT, IRS], &e("C")])), "AB\n\nC\n");
        // trailing blanks and trailing empty lines and pages are not kept
        assert_eq!(rendered(&scs(&[&e("X   "), &[NL, NL, NL, FF, FF]])), "X\n");
        assert_eq!(rendered(&[]), "\n");
    }

    #[test]
    fn overprinting_keeps_what_is_not_blank_and_backspace_stops_at_the_margin() {
        assert_eq!(rendered(&scs(&[&e("A C"), &[CR], &e("xBy")])), "ABC\n");
        assert_eq!(rendered(&scs(&[&e("AB"), &[BS, BS, BS], &e("xy"), &e("C")])), "ABC\n");
        assert_eq!(rendered(&[SUB, 0x41]), "?\n", "a substitute prints as a question mark; a required blank is a blank");
    }

    #[test]
    fn print_positions_are_absolute_or_relative() {
        assert_eq!(rendered(&scs(&[&[PP, AHPP, 5], &e("X")])), "    X\n");
        assert_eq!(rendered(&scs(&[&e("A"), &[PP, RHPP, 3], &e("B")])), "A   B\n");
        assert_eq!(rendered(&scs(&[&[PP, AVPP, 3], &e("LINE 3"), &[PP, RVPP, 2], &e("LINE 5")])), "\n\nLINE 3\n\nLINE 5\n");
        // a line above the one the page is at is on the next page
        assert_eq!(rendered(&scs(&[&[PP, AVPP, 4], &e("LOW"), &[PP, AVPP, 2], &e("NEXT")])), "\n\n\nLOW\n\u{c}\nNEXT\n");
        assert_eq!(rendered(&scs(&[&[PP, AHPP, 0], &e("M")])), "M\n");
        let mut t = ScsText::new();
        t.feed(&scs(&[&[PP, 0x99, 1, 0x01, 0x01, BEL, ENP, INP, IFS, 0x00], &e("Z")]));
        assert_eq!(t.text(), "Z\n");
        assert_eq!(t.unknown.iter().map(|(k, v)| (k.shown(), *v)).collect::<Vec<_>>(), [("1".to_string(), 2), ("(52, 153)".to_string(), 1)]);
    }

    #[test]
    fn set_commands_are_skipped_by_their_length_and_transparent_data_is_characters() {
        assert_eq!(rendered(&scs(&[&[CSP, 0xd2, 4, 0x48, 0x00, 0x01], &e("AFTER")])), "AFTER\n");
        assert_eq!(rendered(&scs(&[&[CSP, 0xd1, 0], &e("ZERO")])), "ZERO\n", "a length of zero still takes its own byte");
        assert_eq!(rendered(&scs(&[&[TRN, 4, 0xc1, 0x15, 0x05, 0xc2], &e("!")])), "A  B!\n");
        // a command cut by the end of a write is finished by the next
        let whole = scs(&[&e("A"), &[CSP, 0xd2, 4, 0x48, 0, 1], &[PP, AHPP, 4], &[TRN, 2, 0xc2, 0xc3], &e("D")]);
        for cut in 0..whole.len() {
            let mut t = ScsText::new();
            t.feed(&whole[..cut]);
            t.feed(&whole[cut..]);
            assert_eq!(t.text(), "A  BCD\n", "cut at {cut}");
        }
    }

    #[test]
    fn pages_are_counted_when_something_is_on_them() {
        let mut t = ScsText::new();
        assert_eq!(t.page_count(), 1);
        t.feed(&scs(&[&e("ONE"), &[FF, FF], &e("THREE"), &[FF]]));
        assert_eq!(t.page_count(), 2);
        assert!(prints(&e("X")) && !prints(&[CSP, 0xd2, 4, 0x48, 0, 1, NL, FF]) && !prints(&e("   ")));
    }

    #[derive(Default)]
    struct Log {
        events: Vec<String>,
        said: Vec<String>,
    }

    impl PrinterLog for Log {
        fn event(&mut self, kind: &str, text: &str) {
            self.events.push(format!("{kind} {text}"));
        }

        fn say(&mut self, line: &str) {
            self.said.push(line.to_string());
        }
    }

    /// A write as the controller hands it over: TH, RH with its chain bits, the SCS.
    fn frame(begin: bool, end: bool, ru: &[u8]) -> Vec<u8> {
        scs(&[&[0x2e, 0x00, if begin { 0x02 } else { 0 } | u8::from(end), 0x80, 0x00], ru])
    }

    fn folder(name: &str) -> PathBuf {
        let folder = std::env::temp_dir().join(format!("solstice-printer-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        folder
    }

    /// A spooled file as the system sends it: a chain of many writes, the first opening it
    /// (`2B D1 03 81 FF ...` and the first print), the last a one-byte element.
    fn spooled(text: &str) -> Vec<Vec<u8>> {
        vec![
            frame(true, false, &scs(&[&[CSP, 0xd1, 3, 0x81, 0xff, 0, 0, 0, 0], &e(text), &[NL]])),
            frame(false, false, &scs(&[&e("MORE"), &[FF]])),
            frame(false, true, &[0x00]),
        ]
    }

    #[test]
    fn a_job_is_a_text_file_and_its_raw_scs_numbered_on_from_the_folders_last() {
        let folder = folder("numbered");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("000041.txt"), "an earlier run's\n").unwrap();
        std::fs::write(folder.join("notes.txt"), "not a job\n").unwrap();
        let mut p = Printer::new("3.0", "3812-1", &folder);
        let mut log = Log::default();
        let setup = [CSP, 0xd1, 3, 0x81, 0x00];

        // the page set-up, a chain of one write, is held
        p.write(&frame(true, true, &setup), &mut log).unwrap();
        assert!(log.events.is_empty());
        // the spooled file's chain begins job 42, which takes the set-up
        let file = spooled("REPORT");
        p.write(&file[0], &mut log).unwrap();
        assert_eq!(log.events, [format!("PRINTER Station 3.0: print job 000042 started ({}).", folder.join("000042.txt").display())]);
        assert_eq!(std::fs::read_to_string(folder.join("000042.txt")).unwrap(), "", "no page complete yet");
        p.write(&file[1], &mut log).unwrap();
        assert_eq!(std::fs::read_to_string(folder.join("000042.txt")).unwrap(), "REPORT\nMORE\n\u{c}", "page 1 is on disk");
        assert!(!folder.join("000042.scs").exists());
        // its last write ends the chain, and the job
        p.write(&file[2], &mut log).unwrap();
        assert_eq!(log.events[1], "PRINTER Station 3.0: print job 000042 ended -- 1 page(s), 27 byte(s) of SCS (its chain ended).");
        assert_eq!(std::fs::read_to_string(folder.join("000042.txt")).unwrap(), "REPORT\nMORE\n");
        let raw: Vec<u8> = scs(&[&setup, &file[0][5..], &file[1][5..], &file[2][5..]]);
        assert_eq!(std::fs::read(folder.join("000042.scs")).unwrap(), raw);
        assert_eq!(log.said[0], "PRINTER 3.0| RH 03 80 00, 5 byte(s), end of chain");
        assert_eq!(log.said[1], "PRINTER 3.0| RH 02 80 00, 16 byte(s)");

        // the run ends in the middle of the next file: what arrived is the job's
        p.write(&frame(true, false, &e("UNFINISHED")), &mut log).unwrap();
        assert_eq!(p.close("the run ended", &mut log).unwrap(), Some(folder.join("000043.txt")));
        assert_eq!(std::fs::read_to_string(folder.join("000043.txt")).unwrap(), "UNFINISHED\n");
        assert_eq!(log.events.last().unwrap(), "PRINTER Station 3.0: print job 000043 ended -- 1 page(s), 10 byte(s) of SCS (the run ended).");
        assert_eq!((p.jobs, p.next_number()), (2, 44));
        assert_eq!(p.close("again", &mut log).unwrap(), None);
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn a_chain_of_one_write_that_prints_is_a_job_and_a_short_write_is_ignored() {
        let folder = folder("one-write");
        let mut p = Printer::new("2.1", "3812-1", &folder);
        let mut log = Log::default();
        assert_eq!(p.next_number(), 1, "no folder yet");
        p.write(&[0x2e, 0x00], &mut log).unwrap();
        assert!(log.said.is_empty());
        p.write(&frame(true, true, &[CSP, 0xd1, 3, 0x81, 0x00]), &mut log).unwrap();
        p.write(&frame(true, true, &e("HELLO")), &mut log).unwrap();
        assert_eq!(std::fs::read_to_string(folder.join("000001.txt")).unwrap(), "HELLO\n");
        assert_eq!(std::fs::read(folder.join("000001.scs")).unwrap().len(), 5 + 5);
        // set-up after the last job is no job's
        p.write(&frame(true, true, &[CSP, 0xd1, 3, 0x81, 0x00]), &mut log).unwrap();
        assert_eq!(p.close("the printer's session ended", &mut log).unwrap(), None);
        assert_eq!(p.jobs, 1);
        std::fs::remove_dir_all(folder).unwrap();
    }

    /// The spooled files of each release and printer measured, as their writes came (RH and
    /// the chain set-up): every one is a job of its own, whatever Set commands come before it.
    #[test]
    fn every_releases_spooled_files_are_one_job_each() {
        let long = [CSP, 0xd2, 0x0a, 0x48, 0, 0, 0, 0, 0, 0, 0, 0xfe];
        let short = [CSP, 0xd2, 0x07, 0x48, 0, 0, 0, 0, 0xfe];
        let format = [CSP, 0xc6, 2, 0x0c, CSP, 0xd2, 4, 0x29, 0, 0x0a];
        // what each sent in chains of one write before a spooled file
        let cases: [(&str, &str, Vec<&[u8]>); 4] = [
            ("V3R2, V3R1, V2R3", "3812-1", vec![&long]),
            ("V2R1", "3812-1", vec![&short]),
            ("V1R1", "3812-1", vec![&short]),
            ("V1R1", "5225-1", vec![]),
        ];
        for (n, (release, device, before)) in cases.iter().enumerate() {
            let folder = folder(&format!("release-{n}"));
            let mut p = Printer::new("1.0", device, &folder);
            let mut log = Log::default();
            p.write(&frame(true, true, &format), &mut log).unwrap();
            for name in ["FIRST", "SECOND", "THIRD"] {
                for set in before {
                    p.write(&frame(true, true, set), &mut log).unwrap();
                }
                for w in spooled(name) {
                    p.write(&w, &mut log).unwrap();
                }
            }
            p.close("the printer's session ended", &mut log).unwrap();
            assert_eq!(p.jobs, 3, "{release} {device}: {:?}", log.events);
            for (i, name) in ["FIRST", "SECOND", "THIRD"].iter().enumerate() {
                let text = std::fs::read_to_string(folder.join(format!("{:06}.txt", i + 1))).unwrap();
                assert_eq!(text, format!("{name}\nMORE\n"), "{release} {device} job {}", i + 1);
            }
            assert!(!folder.join("000004.txt").exists());
            std::fs::remove_dir_all(folder).unwrap();
        }
    }

    /// A spooled file's long chain is on disk a page at a time, and whole when it ends.
    #[test]
    fn a_spooled_files_one_long_chain_is_on_disk_a_page_at_a_time() {
        let folder = folder("stream");
        let mut p = Printer::new("3.0", "3812-1", &folder);
        let mut log = Log::default();
        let text = |n: u64| std::fs::read_to_string(folder.join(format!("{n:06}.txt"))).unwrap();

        // page 1 under way: nothing complete yet
        p.write(&frame(true, false, &scs(&[&e("PAGE ONE"), &[NL]])), &mut log).unwrap();
        assert_eq!(text(1), "");
        // page 1 complete, page 2 under way, a print position cut by the end of the write
        p.write(&frame(false, false, &scs(&[&e("LINE 2"), &[FF], &e("PAGE TWO"), &[NL, PP, AVPP]])), &mut log).unwrap();
        assert_eq!(text(1), "PAGE ONE\nLINE 2\n\u{c}");
        // AVPP 1 above the line: page 3; then a page of nothing, page 5 under way
        p.write(&frame(false, false, &scs(&[&[1], &e("PAGE THREE"), &[FF, FF], &e("PAGE FIVE")])), &mut log).unwrap();
        assert_eq!(text(1), "PAGE ONE\nLINE 2\n\u{c}PAGE TWO\n\u{c}PAGE THREE\n\u{c}\n\u{c}");
        // the chain ends: the file is the job's text, whole, and the job is over
        p.write(&frame(false, true, &[NL]), &mut log).unwrap();
        let whole = "PAGE ONE\nLINE 2\n\u{c}PAGE TWO\n\u{c}PAGE THREE\n\u{c}\n\u{c}PAGE FIVE\n";
        assert_eq!(text(1), whole);
        assert_eq!(log.events.last().unwrap(), "PRINTER Station 3.0: print job 000001 ended -- 4 page(s), 50 byte(s) of SCS (its chain ended).");

        // what it counted: every write's SCS, the job, the pages something was printed on
        assert_eq!(p.tally, Tally { bytes: 50, writes: 4, jobs: 1, pages: 4 });
        assert_eq!(std::fs::read(folder.join("000001.scs")).unwrap().len(), 50);
        assert_eq!(p.close("the run ended", &mut log).unwrap(), None, "nothing left open");
        std::fs::remove_dir_all(folder).unwrap();
    }

    /// Two runs of the same writes, one saved and loaded in the middle of the long chain, write
    /// the same job and count only what each printer saw.
    #[test]
    fn a_state_taken_in_the_middle_of_a_long_chain_goes_on_where_it_stood() {
        let writes = [
            frame(true, true, &[CSP, 0xd1, 3, 0x81, 0x00]),
            frame(true, false, &scs(&[&e("ONE"), &[FF], &e("TWO")])),
            frame(false, false, &scs(&[&[FF], &e("THREE"), &[FF]])),
            frame(false, true, &e("FOUR")),
        ];
        let run = |name: &str, cut: Option<usize>| {
            let folder = folder(name);
            let mut p = Printer::new("3.0", "3812-1", &folder);
            let mut log = Log::default();
            for (i, w) in writes.iter().enumerate() {
                if cut == Some(i) {
                    let mut w = solstice_formats::state::Writer::new();
                    p.save_state(&mut w);
                    let bytes = w.into_bytes();
                    p = Printer::new("3.0", "3812-1", &folder);
                    let mut r = solstice_formats::state::Reader::new(&bytes, "printer");
                    p.load_state(&mut r).unwrap();
                    r.finish().unwrap();
                }
                p.write(w, &mut log).unwrap();
            }
            let text = std::fs::read_to_string(folder.join("000001.txt")).unwrap();
            std::fs::remove_dir_all(folder).unwrap();
            (text, p.tally)
        };
        let (whole, tally) = run("uncut", None);
        assert_eq!(whole, "ONE\n\u{c}TWO\n\u{c}THREE\n\u{c}FOUR\n");
        assert_eq!(tally.pages, 4);
        let (text, tally) = run("cut", Some(2));
        assert_eq!(text, whole);
        assert_eq!((tally.jobs, tally.pages, tally.writes), (0, 2, 2), "THREE and FOUR are the loaded printer's");
    }
}
