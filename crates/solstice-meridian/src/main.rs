//! Meridian: carries Solstice machines' SDLC lines (each a serial pseudowire over UDP) onto 802.2
//! LLC2 on an Ethernet, over TCP to another data link switch (DLSw, RFC 1795), or as circuits of a
//! snusnu concentrator, one converter per line, each its own thread.
//!
//!     meridian CONFIG.toml
//!     meridian "udp ADDRESS:PORT|fd:N [PEER:PORT]" STATION TAP OWN-ADDRESS OTHER-ADDRESS [--role auto|primary|secondary] [--status FILE] [--commands FILE]
//!
//! The file has a `[[line]]` table per line, a `[dlsw]` table if a line goes over DLSw
//! ([`solstice_meridian::config::from_toml`]) and a `[summary]` table for a summary of every
//! line; the command line gives one line, on a TAP.  The program is the library's
//! [`solstice_meridian::start`] with its lines over UDP and its log on standard output.

use solstice_meridian::{config, Context};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let cfg = match args.as_slice() {
        [file] if file.ends_with(".toml") => std::fs::read_to_string(file)
            .map_err(|e| format!("{file}: {e}"))
            .and_then(|text| config::from_toml(&text).map_err(|e| format!("{file}: {e}"))),
        _ => config::from_args(args).map(|l| config::Config {
            dlsw: None,
            snusnu: None,
            lines: vec![l],
            lans: Vec::new(),
            summary: Default::default(),
        }),
    };
    let running = cfg.and_then(|cfg| {
        solstice_meridian::start(cfg, &mut solstice_meridian::udp_line, Context::stdout())
    });
    match running {
        Ok(r) => r.wait(),
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(2)
        }
    }
}
