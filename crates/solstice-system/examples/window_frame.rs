//! Draw the panel's window for a wire read from a file, with a fixed clock, so the picture can be
//! compared with another drawer's: line i arrives at wall second 1000 + i/100, and the frame is
//! drawn a twentieth of a second after the last.
//!
//!     cargo run -p solstice-system --example window_frame -- WIRE OUT.png [--ended]
//!
//! `--ended`: the wire ends after its last line, and the frame is drawn five seconds on.

use std::path::Path;

use solstice_system::window::Picture;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() < 2 {
        eprintln!("usage: window_frame WIRE OUT.png [--ended]");
        std::process::exit(2);
    }
    let wire = std::fs::read_to_string(&args[0]).unwrap_or_else(|e| {
        eprintln!("window_frame: {}: {e}", args[0]);
        std::process::exit(2);
    });
    let mut p = Picture::default();
    for (i, line) in wire.lines().enumerate() {
        p.take_line(line, 1000.0 + i as f64 * 0.01);
    }
    p.wall += 0.05;
    if args.iter().any(|a| a == "--ended") {
        p.readout.ended();
        p.wall += 5.0;
    }
    let now = p.readout.meters.clock(p.wall);
    p.readout.meters.animate(now);
    let img = p.image().unwrap_or_else(|e| {
        eprintln!("window_frame: {e}");
        std::process::exit(3);
    });
    if let Err(e) = img.write_png(Path::new(&args[1])) {
        eprintln!("window_frame: {e}");
        std::process::exit(1);
    }
    println!("{} {}x{}", args[1], img.width(), img.height());
}
