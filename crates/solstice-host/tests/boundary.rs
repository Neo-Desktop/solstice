//! The workspace calls into its host through `solstice-host` and nowhere else.  Every source file
//! of every other crate is read for what only the host crate may say -- the host system's
//! modules (`std::os`, but for its C types), a block of foreign functions, a choice of operating
//! system or CPU, a host path, a host tool, the host's user variables -- and each file may say
//! it no more often than `boundary.allow` lets it.  The allowance only falls: a file that says
//! it less often than allowed is told to lower its line, so what has moved stays moved.
//!
//! `SOLSTICE_BOUNDARY_WRITE=1 cargo test -p solstice-host --test boundary` rewrites the file
//! from what the sources say now; its diff is the review.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

const ALLOW: &str = "boundary.allow";

/// A rule's name, and the texts that break it.  Three rules count more than their texts: `std-os`
/// a host module however it is reached ([`std_os_hits`]), `foreign-block` an `extern` block of
/// any ABI ([`foreign_block_hits`]), and `host-choice` `unix` or `windows` in a `cfg` predicate
/// ([`family_word_hits`]).
const RULES: &[(&str, &[&str])] = &[
    ("std-os", &[]),
    ("foreign-block", &["#[link("]),
    ("host-choice", &["target_os", "target_family", "target_arch", "target_vendor", "target_env", "consts::OS"]),
    ("host-path", &["\"/proc", "\"/sys/", "\"/sys\"", "\"/dev/", "\"/var/tmp"]),
    ("host-env", &["var(\"HOME\")", "var(\"USER\")", "var_os(\"HOME\")", "var_os(\"USER\")"]),
    // a process is started by solstice-host (`process::program`, a `tool::Tool`), and a host
    // program is named there: in a variable as much as in a call.  "tar" is a file's extension
    // too, so it is counted where it is passed or bound, not where it is compared
    (
        "process",
        &["Command::new(", "\"gzip\"", "\"bzip2\"", "\"curl\"", "\"bwrap\"", "\"qemu-img\"", "\"qemu-io\"", "\"uname\"", "\"clang\"", "(\"tar\"", "\"tar\",", "\"tar\";"],
    ),
    // a connection is ended by solstice-host (`net::end_connection`, `net::end_reading`), which
    // wakes its blocked reader where `shutdown` does not (Windows)
    ("shutdown", &["Shutdown::Both", "Shutdown::Read", "Shutdown::Write"]),
    // the keyboard is read by solstice-host (`term::read_keys`): a console waits otherwise
    ("keyboard", &["stdin().lock()", "stdin().read("]),
    // a connection is opened by solstice-host (`net::connect`), which adds the time the host
    // takes to refuse a closed port (Windows: about two seconds)
    ("connect", &["connect_timeout("]),
    // whether a display is reachable is solstice-host's (`display::reachable`), and taking it
    // from a program's environment (`display::hide`): X11's and Wayland's rule, not macOS's
    ("display-env", &["\"DISPLAY\"", "\"WAYLAND_DISPLAY\""]),
    // a shared library is named by solstice-host (`dylib::versioned`): each family has its way
    ("library-name", &[".so.", ".dylib\"", ".dll\""]),
    // IBM i's PASE refuses the standard library's way of copying a descriptor
    ("try-clone", &[".try_clone()"]),
];

fn is_ident(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// The standard library's host modules: `std::os::unix`, or `os::unix` within a `use std::{..}`.
/// `os::raw` is the C types, which are no host's own; `crate::os::` is a crate's own module.
fn std_os_hits(line: &str) -> usize {
    line.match_indices("os::")
        .filter(|(i, _)| {
            let before = &line[..*i];
            let reached = before.ends_with("std::") || !before.chars().next_back().is_some_and(|c| is_ident(c) || c == ':');
            reached && !line[i + 4..].starts_with("raw") && line[i + 4..].starts_with(|c: char| c.is_ascii_lowercase())
        })
        .count()
}

/// A block of foreign functions: `extern`, an ABI or none, then `{`.
fn foreign_block_hits(line: &str) -> usize {
    line.match_indices("extern")
        .filter(|(i, _)| {
            if line[..*i].chars().next_back().is_some_and(is_ident) {
                return false;
            }
            let mut rest = line[i + 6..].trim_start();
            if rest.len() == line[i + 6..].len() && !rest.starts_with('"') && !rest.starts_with('{') {
                return false; // `externs`, say
            }
            if let Some(abi) = rest.strip_prefix('"') {
                let Some(end) = abi.find('"') else { return false };
                rest = abi[end + 1..].trim_start();
            }
            rest.starts_with('{')
        })
        .count()
}

/// `unix` or `windows` as a word within a `cfg(..)`, `cfg!(..)` or `cfg_attr(..)` predicate:
/// `cfg(not(windows))`, `cfg(any(unix, ..))`, `cfg_attr(unix, ..)`.
fn family_word_hits(line: &str) -> usize {
    let mut n = 0;
    for open in ["cfg(", "cfg!(", "cfg_attr("] {
        for (i, _) in line.match_indices(open) {
            if line[..i].chars().next_back().is_some_and(is_ident) {
                continue;
            }
            let start = i + open.len();
            let mut depth = 1;
            let end = line[start..]
                .char_indices()
                .find(|&(_, c)| {
                    depth += match c {
                        '(' => 1,
                        ')' => -1,
                        _ => 0,
                    };
                    depth == 0
                })
                .map_or(line.len(), |(j, _)| start + j);
            // the words outside its strings: `target_os = "windows"` is target_os's
            let words: String = line[start..end].split('"').step_by(2).collect::<Vec<_>>().join(" ");
            n += words.split(|c: char| !is_ident(c)).filter(|w| *w == "unix" || *w == "windows").count();
        }
    }
    n
}

/// How often `line` breaks the rule named `rule`.
fn hits(line: &str, rule: &str) -> usize {
    let needles = RULES.iter().find(|(r, _)| *r == rule).unwrap_or_else(|| panic!("no rule is called {rule}")).1;
    let plain: usize = needles.iter().map(|n| line.matches(n).count()).sum();
    plain
        + match rule {
            "std-os" => std_os_hits(line),
            "foreign-block" => foreign_block_hits(line),
            "host-choice" => family_word_hits(line),
            _ => 0,
        }
}

fn sources(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for e in entries.flatten() {
        let p = e.path();
        let name = e.file_name();
        if p.is_dir() {
            if name != "target" && !name.to_string_lossy().starts_with('.') {
                sources(&p, out);
            }
        } else if p.extension().is_some_and(|x| x == "rs") {
            out.push(p);
        }
    }
}

/// (file, rule) -> the lines that break it, for every crate but this one.
fn census(crates: &Path) -> BTreeMap<(String, &'static str), Vec<String>> {
    let mut files = Vec::new();
    for e in std::fs::read_dir(crates).unwrap().flatten() {
        if e.path().is_dir() && e.file_name() != "solstice-host" && e.path().join("Cargo.toml").exists() {
            sources(&e.path(), &mut files);
        }
    }
    let mut found: BTreeMap<(String, &'static str), Vec<String>> = BTreeMap::new();
    for f in files {
        let text = std::fs::read_to_string(&f).unwrap();
        let rel = f.strip_prefix(crates).unwrap().to_string_lossy().replace('\\', "/");
        for (n, line) in text.lines().enumerate() {
            if line.trim_start().starts_with("//") {
                continue;
            }
            for (rule, _) in RULES {
                for _ in 0..hits(line, rule) {
                    found.entry((rel.clone(), rule)).or_default().push(format!("{rel}:{}: {}", n + 1, line.trim()));
                }
            }
        }
    }
    found
}

fn allowed(text: &str) -> BTreeMap<(String, String), usize> {
    text.lines()
        .filter(|l| !l.trim().is_empty() && !l.starts_with('#'))
        .map(|l| {
            let f: Vec<&str> = l.split_whitespace().collect();
            assert_eq!(f.len(), 3, "{ALLOW}: `{l}`: a line is `FILE RULE COUNT`");
            ((f[0].to_string(), f[1].to_string()), f[2].parse().unwrap_or_else(|_| panic!("{ALLOW}: `{l}`: COUNT is a number")))
        })
        .collect()
}

#[test]
fn only_the_host_crate_calls_into_the_host() {
    let here = Path::new(env!("CARGO_MANIFEST_DIR"));
    let crates = here.parent().unwrap();
    let found = census(crates);
    let allow_path = here.join(ALLOW);
    if std::env::var_os("SOLSTICE_BOUNDARY_WRITE").is_some() {
        let mut out = String::from(
            "# What each file outside solstice-host may still say of the host (tests/boundary.rs):\n\
             # FILE RULE COUNT.  Counts only fall; a file reaches none by moving its host calls\n\
             # into solstice-host.\n",
        );
        for ((file, rule), lines) in &found {
            out.push_str(&format!("{file} {rule} {}\n", lines.len()));
        }
        std::fs::write(&allow_path, out).unwrap();
        return;
    }
    let allow = allowed(&std::fs::read_to_string(&allow_path).unwrap_or_default());
    let mut wrong = Vec::new();
    for ((file, rule), lines) in &found {
        let may = allow.get(&(file.clone(), rule.to_string())).copied().unwrap_or(0);
        if lines.len() > may {
            wrong.push(format!(
                "{file}: {} {rule} where {may} are allowed -- call solstice-host for it (add the call there if it has none):\n    {}",
                lines.len(),
                lines.join("\n    ")
            ));
        } else if lines.len() < may {
            wrong.push(format!("{file}: {} {rule} where {may} are allowed -- lower its line in {ALLOW} to {}", lines.len(), lines.len()));
        }
    }
    for ((file, rule), may) in &allow {
        if !RULES.iter().any(|(r, _)| r == rule) {
            wrong.push(format!("{ALLOW}: `{file} {rule}`: no rule is called {rule}"));
        } else if *may > 0 && !found.keys().any(|(f, r)| f == file && r == rule) {
            wrong.push(format!("{file}: no {rule} left -- remove its line from {ALLOW}"));
        }
    }
    assert!(wrong.is_empty(), "the host boundary:\n{}", wrong.join("\n"));
}

#[test]
fn a_rule_counts_what_it_names_and_not_the_c_types() {
    assert_eq!(hits("use std::os::raw::c_int;", "std-os"), 0);
    assert_eq!(hits("use std::os::unix::fs::MetadataExt; use std::os::fd::AsFd;", "std-os"), 2);
    assert_eq!(hits("#[cfg(target_os = \"linux\")]", "host-choice"), 1);
}

#[test]
fn a_host_module_counts_reached_through_a_use_group() {
    assert_eq!(hits("use std::{fs, os::unix::fs::PermissionsExt};", "std-os"), 1);
    assert_eq!(hits("use std::{io, os::windows::io::AsRawHandle, os::fd::AsFd};", "std-os"), 2);
    assert_eq!(hits("use std::{os::raw::c_int, fs};", "std-os"), 0);
    assert_eq!(hits("use crate::os::imp; solstice_host::os::x(); let chaos::y = 1;", "std-os"), 0);
}

#[test]
fn a_foreign_block_counts_whatever_its_abi() {
    for line in ["extern \"C\" {", "extern \"C\"{", "extern {", "extern \"C-unwind\" {", "unsafe extern \"system\" {", "#[link(name = \"m\")]"] {
        assert_eq!(hits(line, "foreign-block"), 1, "{line}");
    }
    for line in ["extern crate core;", "pub extern \"C\" fn f() {", "let externs = {"] {
        assert_eq!(hits(line, "foreign-block"), 0, "{line}");
    }
}

#[test]
fn a_family_counts_in_every_cfg_predicate() {
    for line in [
        "#[cfg(unix)]",
        "#[cfg(windows)]",
        "#[cfg(not(windows))]",
        "#[cfg(any(unix, test))]",
        "#[cfg(all(unix, feature = \"x\"))]",
        "#[cfg_attr(unix, allow(dead_code))]",
        "if cfg!(not(unix)) {",
        "if cfg!(windows) {",
    ] {
        assert_eq!(hits(line, "host-choice"), 1, "{line}");
    }
    assert_eq!(hits("#[cfg(any(unix, windows))]", "host-choice"), 2);
    assert_eq!(hits("#[cfg(feature = \"unixy\")] let windows = 2; f(unix);", "host-choice"), 0);
    assert_eq!(hits("#[cfg(target_os = \"windows\")]", "host-choice"), 1, "target_os's, once");
}

#[test]
fn the_host_paths_and_programs_count() {
    assert_eq!(hits("let p = \"/sys\";", "host-path"), 1);
    assert_eq!(hits("let p = \"/sys/class/net\";", "host-path"), 1);
    assert_eq!(hits("program(\"tar\").arg(x); let t = \"tar\";", "process"), 2);
    assert_eq!(hits("e.extension().is_some_and(|x| x == \"tar\")", "process"), 0);
    assert_eq!(hits("Command::new(\"qemu-img\")", "process"), 2, "qemu-img is a Tool");
    assert_eq!(hits("program(\"qemu-io\")", "process"), 1, "qemu-io is a Tool");
}
