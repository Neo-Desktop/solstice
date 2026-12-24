//! Replay a printer station's writes from a file, one hex frame to a line (TH, RH, SCS), into
//! a folder, and print what the station said: a form two printers can be compared in.  A line
//! `close WHY` ends the printer's session.
//!
//!     cargo run -p solstice-system --example printer_dump -- FRAMES.txt FOLDER

use std::path::Path;

use solstice_system::printer::{Printer, PrinterLog};

struct Log;

impl PrinterLog for Log {
    fn event(&mut self, kind: &str, text: &str) {
        println!("EVENT {kind} {text}");
    }

    fn say(&mut self, line: &str) {
        println!("{line}");
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let mut p = Printer::new("3.0", "3812-1", Path::new(&args[2]));
    for line in std::fs::read_to_string(&args[1]).expect("the frames read").lines() {
        if let Some(why) = line.strip_prefix("close ") {
            println!("closed {:?}", p.close(why, &mut Log).expect("the job is written").map(|p| p.display().to_string()));
            continue;
        }
        let frame: Vec<u8> = (0..line.len() / 2).map(|i| u8::from_str_radix(&line[2 * i..2 * i + 2], 16).expect("hex")).collect();
        p.write(&frame, &mut Log).expect("the job is written");
    }
    println!("jobs {} next {}", p.jobs, p.next_number());
}
