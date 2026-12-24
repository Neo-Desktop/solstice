//! A printer on the cable of a twinax controller on its own code (the B10's 6140): what the
//! controller's code sent it, as a continuous form.
//!
//! The controller passes the printer the SCS of the system's writes and nothing that says where
//! a spooled file ends: a file's end, a file deleted while it prints and a writer held at once
//! all look on the cable like more print data.  So this printer keeps no jobs.  It is paper
//! that comes out of the printer: everything the cable brings goes on the end of
//! `printer.txt` (its text) and `printer.scs` (its bytes) in the station's folder, until
//! nothing has come for [`EJECT_NS`].  Then the paper is torn off: the two files become the next
//! numbered pair (`000001.txt` and `000001.scs`, numbered on from the folder's last), and the
//! next data begins a new `printer.txt`.
//!
//! The operator may take the paper at any time: `printer.txt` or `printer.scs` moved away or
//! deleted, the next data begins it again.  The text file is written a page at a time, as each
//! page is complete; the page being printed is written at the tear.

use std::io::{self, Write};
use std::path::{Path, PathBuf};

use solstice_formats::ebcdic;

use crate::printer::{next_number, PrinterLog, ScsText, Tally};

/// How long nothing on the cable tears the paper off: 30 s of the machine's time (chosen: the
/// writer goes from one spooled file to the next within a second or two).
pub const EJECT_NS: u64 = 30_000_000_000;

/// The file the paper is printed into, `printer.txt` or `printer.scs`.
const PAPER: &str = "printer";

/// SCS new line.
const NL: u8 = 0x15;

/// One printer on a controller's cable: `name` its address ("2.0.1"), `folder` where its paper
/// goes.
pub struct CablePrinter {
    pub name: String,
    pub device: String,
    pub folder: PathBuf,
    /// A writer holds the printer: its LU-LU session is bound.
    pub bound: bool,
    /// What this printer has taken and printed since it was made: `jobs` counts the tears.
    pub tally: Tally,
    /// The paper since the last tear.
    scs: ScsText,
    /// The complete pages of `scs` in `printer.txt`.
    on_disk: usize,
    /// The pages of `scs` already in `tally`.
    counted: u64,
    /// Something came since the last tear.
    printing: bool,
    /// Data came since the last [`CablePrinter::tick`], and the machine's time the cable last
    /// brought data at (as `tick` saw it).
    data_came: bool,
    last_data: u64,
}

impl CablePrinter {
    pub fn new(name: &str, device: &str, folder: &Path) -> CablePrinter {
        CablePrinter {
            name: name.to_string(),
            device: device.to_string(),
            folder: folder.to_path_buf(),
            bound: false,
            tally: Tally::default(),
            scs: ScsText::new(),
            on_disk: 0,
            counted: 0,
            printing: false,
            data_came: false,
            last_data: 0,
        }
    }

    fn paper(&self, ext: &str) -> PathBuf {
        self.folder.join(format!("{PAPER}.{ext}"))
    }

    fn append(&self, ext: &str, data: &[u8]) -> io::Result<()> {
        if data.is_empty() {
            return Ok(());
        }
        std::fs::create_dir_all(&self.folder)?;
        std::fs::OpenOptions::new().create(true).append(true).open(self.paper(ext))?.write_all(data)
    }

    /// What the controller sent the printer: `data`, and in `lost` where in it an overrun lost
    /// bytes and how many.  A loss is a line of its own in the text, the bytes as they came.
    pub fn take(&mut self, data: &[u8], lost: &[(usize, usize)], log: &mut dyn PrinterLog) -> io::Result<()> {
        if data.is_empty() && lost.is_empty() {
            return Ok(());
        }
        if !self.printing {
            self.printing = true;
            self.tally.jobs += 1;
            log.event("PRINTER", &format!("Station {}: printing into {}.", self.name, self.paper("txt").display()));
        }
        self.data_came = true;
        self.tally.bytes += data.len() as u64;
        self.append("scs", data)?;
        let mut from = 0;
        for &(at, n) in lost {
            let at = at.clamp(from, data.len());
            self.scs.feed(&data[from..at]);
            log.say(&format!("PRINTER {}| {n} byte(s) the printer did not store (an overrun): lost", self.name));
            let note = ebcdic::cp037_encode(&format!("[{n} byte(s) lost on the cable]")).unwrap_or_default();
            self.scs.feed(&[&[NL][..], &note, &[NL]].concat());
            from = at;
        }
        self.scs.feed(&data[from..]);
        let pages = self.scs.printed_pages() as u64;
        self.tally.pages += pages.saturating_sub(self.counted);
        self.counted = pages;
        let done = self.scs.complete_pages();
        if done > self.on_disk {
            self.append("txt", self.scs.pages_text(self.on_disk, done).as_bytes())?;
            self.on_disk = done;
        }
        Ok(())
    }

    /// A look at the machine's time `now`: once nothing has come for [`EJECT_NS`], the paper
    /// is torn off.
    pub fn tick(&mut self, now: u64, log: &mut dyn PrinterLog) -> io::Result<()> {
        if std::mem::take(&mut self.data_came) {
            self.last_data = now;
        }
        if self.printing && now >= self.last_data.saturating_add(EJECT_NS) {
            self.tear("nothing more came", log)?;
        }
        Ok(())
    }

    /// The run ends: the paper is torn off where it stands.
    pub fn close(&mut self, why: &str, log: &mut dyn PrinterLog) -> io::Result<Option<PathBuf>> {
        self.tear(why, log)
    }

    /// Tear the paper off: the page being printed written, `printer.txt` and `printer.scs`
    /// the next numbered pair.  The path of the text, when there was paper.
    fn tear(&mut self, why: &str, log: &mut dyn PrinterLog) -> io::Result<Option<PathBuf>> {
        if !std::mem::take(&mut self.printing) {
            return Ok(None);
        }
        let scs = std::mem::take(&mut self.scs);
        self.append("txt", scs.text_from(self.on_disk).as_bytes())?;
        self.on_disk = 0;
        self.counted = 0;
        let n = next_number(&self.folder);
        let mut text = None;
        for ext in ["txt", "scs"] {
            let to = self.folder.join(format!("{n:06}.{ext}"));
            match std::fs::rename(self.paper(ext), &to) {
                Ok(()) => text = text.or((ext == "txt").then_some(to)),
                // the operator took it
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
        }
        log.event("PRINTER", &format!("Station {}: paper torn off as {n:06} -- {} page(s) ({why}).", self.name, scs.page_count()));
        if !scs.unknown.is_empty() {
            let mut codes: Vec<(String, u64)> = scs.unknown.iter().map(|(k, v)| (k.shown(), *v)).collect();
            codes.sort();
            let codes: Vec<String> = codes.iter().map(|(k, v)| format!("{k} x{v}")).collect();
            log.say(&format!("PRINTER {}| {n:06}: SCS codes not rendered: {}", self.name, codes.join(", ")));
        }
        Ok(text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Log {
        events: Vec<String>,
    }

    impl PrinterLog for Log {
        fn event(&mut self, _kind: &str, text: &str) {
            self.events.push(text.to_string());
        }
        fn say(&mut self, line: &str) {
            self.events.push(line.to_string());
        }
    }

    fn e(text: &str) -> Vec<u8> {
        ebcdic::cp037_encode(text).unwrap()
    }

    fn folder(tag: &str) -> PathBuf {
        let f = std::env::temp_dir().join(format!("solstice-cable-printer-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&f);
        f
    }

    const S: u64 = 1_000_000_000;

    /// Files the writer sends one after another are one paper, however the cable cuts them;
    /// the paper is torn off once nothing has come for a while, and the next data is new paper.
    #[test]
    fn the_cable_is_one_paper_torn_off_when_it_goes_quiet() {
        let dir = folder("quiet");
        let first = [&[0x00, 0x0C][..], &e("FILE ONE"), &[NL], &e("PAGE 1"), &[0x0C], &e("PAGE 2"), &[0x0C, 0x00]].concat();
        let second = [&e("FILE TWO"), &[0x0C, 0x00][..]].concat();
        let stream = [&first[..], &second].concat();
        let (mut p, mut log) = (CablePrinter::new("2.0.1", "5225-1", &dir), Log::default());
        for part in stream.chunks(5) {
            p.take(part, &[], &mut log).unwrap();
            p.tick(S, &mut log).unwrap();
        }
        // the complete pages are on paper as they print
        let paper = std::fs::read_to_string(dir.join("printer.txt")).unwrap();
        assert_eq!(paper, "FILE ONE\nPAGE 1\n\u{c}PAGE 2\n\u{c}FILE TWO\n\u{c}");
        p.tick(S + EJECT_NS - 1, &mut log).unwrap();
        assert!(dir.join("printer.txt").exists(), "not quiet long enough");
        p.tick(S + EJECT_NS, &mut log).unwrap();
        assert!(!dir.join("printer.txt").exists() && !dir.join("printer.scs").exists());
        assert_eq!(std::fs::read_to_string(dir.join("000001.txt")).unwrap(), paper);
        assert_eq!(std::fs::read(dir.join("000001.scs")).unwrap(), stream);
        // the next data is new paper, numbered on
        p.take(&[&e("LATER")[..], &[0x15]].concat(), &[], &mut log).unwrap();
        assert_eq!(p.close("the run ended", &mut log).unwrap(), Some(dir.join("000002.txt")));
        assert_eq!(std::fs::read_to_string(dir.join("000002.txt")).unwrap(), "LATER\n");
        assert_eq!(p.close("again", &mut log).unwrap(), None, "nothing since");
        assert_eq!((p.tally.jobs, p.tally.pages), (2, 4));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The operator takes the paper: the next data begins `printer.txt` again, and the tear
    /// numbers what is there.
    #[test]
    fn the_operator_may_take_the_paper_at_any_time() {
        let dir = folder("taken");
        let (mut p, mut log) = (CablePrinter::new("2.0.1", "5225-1", &dir), Log::default());
        p.take(&[&e("ONE")[..], &[0x0C]].concat(), &[], &mut log).unwrap();
        std::fs::rename(dir.join("printer.txt"), dir.join("mine.txt")).unwrap();
        std::fs::remove_file(dir.join("printer.scs")).unwrap();
        p.take(&[&e("TWO")[..], &[0x0C]].concat(), &[], &mut log).unwrap();
        assert_eq!(std::fs::read_to_string(dir.join("mine.txt")).unwrap(), "ONE\n\u{c}");
        assert_eq!(std::fs::read_to_string(dir.join("printer.txt")).unwrap(), "TWO\n\u{c}");
        p.close("the run ended", &mut log).unwrap();
        assert_eq!(std::fs::read(dir.join("000001.scs")).unwrap(), [&e("TWO")[..], &[0x0C]].concat());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Bytes an overrun lost are a line of their own on the paper; the rest prints on.
    #[test]
    fn lost_bytes_are_a_line_on_the_paper() {
        let dir = folder("lost");
        let (mut p, mut log) = (CablePrinter::new("2.0.1", "5225-1", &dir), Log::default());
        let data = [&e("BEFORE")[..], &e("AFTER")].concat();
        p.take(&data, &[(6, 40)], &mut log).unwrap();
        p.close("the run ended", &mut log).unwrap();
        assert_eq!(std::fs::read_to_string(dir.join("000001.txt")).unwrap(), "BEFORE\n[40 byte(s) lost on the cable]\nAFTER\n");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
