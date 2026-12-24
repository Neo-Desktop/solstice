//! What this program is: its version, and the build the program says it came from.

/// The build a program came from, as its `build.rs` stamped it: the source revision, "+dirty"
/// when tracked files differed from it (else ""), the branch, the profile, when it was built
/// (UTC) and the compiler.  The binary says it once through [`stamp`]; a library with no
/// program behind it has every field "unknown".
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Build {
    pub commit: String,
    pub dirty: String,
    pub branch: String,
    pub profile: String,
    pub built: String,
    pub rustc: String,
}

impl Build {
    pub fn unknown() -> Build {
        let unknown = || "unknown".to_string();
        Build { commit: unknown(), dirty: String::new(), branch: unknown(), profile: unknown(), built: unknown(), rustc: unknown() }
    }
}

static BUILD: std::sync::OnceLock<Build> = std::sync::OnceLock::new();

/// The program says once what it was built from; a later call changes nothing.
pub fn stamp(build: Build) {
    let _ = BUILD.set(build);
}

/// The build the program said it came from ([`Build::unknown`] when it said nothing).
pub fn build() -> Build {
    BUILD.get().cloned().unwrap_or_else(Build::unknown)
}

/// The program's version and its build, as one line -- the second line of every session and
/// what `--version` prints:
/// `solstice 0.2.1 9caec822e59f (main) release, built 2026-10-05T20:10Z, rustc ...`.  A commit
/// with tracked files changed is marked `+dirty`.  It names no one, no host and no path.
pub fn line() -> String {
    let b = build();
    format!("solstice {} {}{} ({}) {}, built {}, {}", env!("CARGO_PKG_VERSION"), b.commit, b.dirty, b.branch, b.profile, b.built, b.rustc)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_line_names_the_program_its_version_and_build() {
        let l = line();
        assert!(l.starts_with(&format!("solstice {} ", env!("CARGO_PKG_VERSION"))), "{l}");
        assert!(l.contains(", built "), "{l}");
        let unknown = Build::unknown();
        assert_eq!(l, format!("solstice {} unknown (unknown) unknown, built unknown, unknown", env!("CARGO_PKG_VERSION")), "nothing stamped: {l}");
        assert_eq!(build(), unknown);
    }
}
