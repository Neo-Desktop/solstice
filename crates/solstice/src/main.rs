//! `solstice <command>`: the machine's command line.
//!
//!     solstice init DIR [--chassis CHASSIS.toml] [--serial PP-SSSSS] [--unique-id HEX12 [--any-unique-id]]
//!                   [--factory-blank] [--model M] [--feature F] [--main-store MB] [--disk-unit N=TYPE[-MODEL] ...]
//!                   [--load-source N] [--station P.S=TYPE-MODEL:PORT ...] [--printer P.S[=TYPE-MODEL] ...]
//!                   [--ethernet TAP] [--no-tape] [--no-printer] [--force]
//!     solstice info DIR | IMAGE
//!     solstice boot DIR --ipl A|B|C|D --keyswitch M|N [--cdrom ISO] [--tape TAP]
//!                   [--stop N] [--terminal operator|trace] [--no-panel]
//!                   [--log-level quiet|verbose] [--wall-clock | --no-wall-clock]
//!                   [--trace | --no-trace]
//!                   [--bus-trace | --no-bus-trace] [--lan-trace silent|quiet|verbose]
//!                   [--twinax-trace silent|quiet|verbose]
//!                   [--show-hidden-input | --no-show-hidden-input]
//!     solstice plugin DIR [the flags of boot but --resume, --ipl, --keyswitch]
//!     solstice pluginpanel [--boot] DIR [the flags of plugin, or with --boot of boot]
//!     solstice config [--md] | --config CHASSIS.toml
//!     solstice panel DIR [--once | --raw]
//!
//! What each does is `solstice_system::cli`.  This binary adds no flag and no observer; it
//! says what it was built from (build.rs stamps the build in).

use std::process::ExitCode;

use solstice_system::cli::{self, Extension};
use solstice_system::version::Build;

struct Program;

impl Extension for Program {
    fn build(&self) -> Build {
        Build {
            commit: env!("SOLSTICE_COMMIT").to_string(),
            dirty: env!("SOLSTICE_DIRTY").to_string(),
            branch: env!("SOLSTICE_BRANCH").to_string(),
            profile: env!("SOLSTICE_PROFILE").to_string(),
            built: env!("SOLSTICE_BUILT").to_string(),
            rustc: env!("SOLSTICE_RUSTC").to_string(),
        }
    }
}

fn main() -> ExitCode {
    let code = cli::main(std::env::args().collect(), &mut Program);
    ExitCode::from(code.clamp(0, 255) as u8)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The build the program says it came from leaves the host: it must not name the user who
    /// built it, or the host, or carry a path.
    #[test]
    fn the_build_names_no_user_no_host_and_no_path() {
        let b = Program.build();
        assert!(b.rustc.starts_with("rustc "), "{b:?}");
        assert!(!b.built.is_empty() && b.built != "unknown", "{b:?}");
        let line = format!("{} {} {} {} {} {}", b.commit, b.dirty, b.branch, b.profile, b.built, b.rustc);
        let host = solstice_host::user::host_name().unwrap_or_default();
        for (what, name) in [("user", solstice_host::user::login().unwrap_or_default()), ("host", host)] {
            assert!(name.len() < 3 || !line.contains(&name), "the build names the {what}: {line}");
        }
        let exe = std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.display().to_string()));
        for path in [solstice_host::user::home().map(|h| h.display().to_string()), exe].into_iter().flatten().filter(|p| p.len() > 1) {
            assert!(!line.contains(&path), "the build carries a path: {line}");
        }
    }
}
