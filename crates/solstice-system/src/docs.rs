//! The pages against the program: the schema and the example in `docs/configuration.md` are the
//! program's own, every link between the pages lands on a page and a heading that exist, and
//! every flag a page gives a command is one the program takes (a `solstice debug` request's, one
//! the debugger's client takes).

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use crate::config::{schema_text, tests::TOUR};

/// The repository: the README and `docs/`.
fn repository() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..")
}

/// Every page, as (its path in the repository, its text): the README and each `docs/*.md`.
fn pages() -> Vec<(String, String)> {
    let root = repository();
    let mut names = vec!["README.md".to_string()];
    let mut docs: Vec<String> = std::fs::read_dir(root.join("docs"))
        .expect("docs/ reads")
        .filter_map(|e| e.ok().map(|e| e.file_name().to_string_lossy().to_string()))
        .filter(|n| n.ends_with(".md"))
        .map(|n| format!("docs/{n}"))
        .collect();
    docs.sort();
    names.extend(docs);
    names.into_iter().map(|n| (n.clone(), std::fs::read_to_string(root.join(&n)).expect("a page reads"))).collect()
}

/// A heading's anchor as the repository's host makes it: lower case, the punctuation dropped,
/// the spaces hyphens.
fn anchor(heading: &str) -> String {
    heading
        .trim()
        .chars()
        .filter_map(|c| match c {
            ' ' => Some('-'),
            '-' | '_' => Some(c),
            c if c.is_alphanumeric() => Some(c.to_lowercase().next().unwrap_or(c)),
            _ => None,
        })
        .collect()
}

/// The anchors of a page's headings, outside its code blocks.
fn anchors(text: &str) -> BTreeSet<String> {
    let mut code = false;
    let mut out = BTreeSet::new();
    for line in text.lines() {
        if line.starts_with("```") {
            code = !code;
        } else if !code && line.starts_with('#') {
            out.insert(anchor(line.trim_start_matches('#')));
        }
    }
    out
}

/// Every link target of a page, outside its code blocks: what follows `](` up to its `)`.
fn links(text: &str) -> Vec<String> {
    let mut code = false;
    let mut out = Vec::new();
    for line in text.lines() {
        if line.starts_with("```") {
            code = !code;
            continue;
        }
        if code {
            continue;
        }
        let mut rest = line;
        while let Some(at) = rest.find("](") {
            rest = &rest[at + 2..];
            if let Some(end) = rest.find(')') {
                out.push(rest[..end].to_string());
                rest = &rest[end..];
            }
        }
    }
    out
}

#[test]
fn the_configuration_page_carries_the_schema_and_the_example_init_writes() {
    let page = include_str!("../../../docs/configuration.md");
    let block = page.split("<!-- schema:begin -->\n").nth(1).and_then(|t| t.split("\n<!-- schema:end -->").next()).unwrap();
    assert_eq!(block, schema_text(true), "docs/configuration.md is stale: regenerate its schema block from `solstice config --md`");
    assert!(page.contains(&format!("```toml\n{TOUR}```")), "docs/configuration.md's example is not the file init writes");
    // ... and the command above it is the one that writes it: the tour's disk units by number,
    // its load source by flag
    let tour = crate::assets::tests::tour();
    let command = page.split("solstice init mymachine --main-store").nth(1).and_then(|t| t.split("```").next()).unwrap().replace("\\\n", " ");
    let words: Vec<&str> = command.split_whitespace().collect();
    let flagged = |flag: &str| words.windows(2).filter(|w| w[0] == flag).map(|w| w[1].to_string()).collect::<Vec<String>>();
    let disk_units: Vec<String> = tour.edits.disk_units.into_iter().map(|g| g.text).collect();
    assert_eq!(flagged("--disk-unit"), disk_units, "docs/configuration.md's example command names the disk units init was tested with");
    assert_eq!(flagged("--load-source"), tour.edits.load_source.into_iter().map(|g| g.text).collect::<Vec<_>>());
    assert_eq!(flagged("--station"), tour.edits.stations.into_iter().map(|g| g.text).collect::<Vec<_>>());
}

#[test]
fn every_link_lands_on_a_page_and_a_heading() {
    let pages = pages();
    assert!(pages.len() >= 7, "the README and docs/ are read: {:?}", pages.iter().map(|p| &p.0).collect::<Vec<_>>());
    let mut bad = Vec::new();
    let mut checked = 0;
    for (name, text) in &pages {
        let dir = Path::new(name).parent().unwrap_or(Path::new(""));
        for target in links(text) {
            if target.starts_with("http://") || target.starts_with("https://") {
                continue;
            }
            // the repository's releases, relative to its pages on the host: no file of the tree
            if target.starts_with("../../releases/") {
                continue;
            }
            checked += 1;
            let (file, heading) = target.split_once('#').map_or((target.as_str(), None), |(f, h)| (f, Some(h)));
            let path = if file.is_empty() { PathBuf::from(name) } else { dir.join(file) };
            let Ok(page) = std::fs::read_to_string(repository().join(&path)) else {
                bad.push(format!("{name}: ({target}): no file {}", path.display()));
                continue;
            };
            if let Some(heading) = heading {
                if !anchors(&page).contains(heading) {
                    bad.push(format!("{name}: ({target}): no heading #{heading} in {}", path.display()));
                }
            }
        }
    }
    assert!(checked > 50, "the links were found: {checked}");
    assert!(bad.is_empty(), "links that land nowhere:\n{}", bad.join("\n"));
}

#[test]
fn every_flag_a_page_gives_a_command_is_the_programs() {
    let usage = crate::cli::USAGE;
    let mut bad = Vec::new();
    let mut checked = 0;
    // testing.md gives solstice-qa's flags, which solstice-qa's own test holds to its usage
    for (name, text) in pages().into_iter().filter(|(n, _)| n != "docs/testing.md") {
        for line in text.lines() {
            let trimmed = line.trim_start();
            if !(trimmed.starts_with("solstice ") || trimmed.starts_with("| `--")) {
                continue;
            }
            // `solstice debug` takes the debugger's requests, each with flags of its own
            let debug = trimmed.starts_with("solstice debug ");
            let takes = |word: &str| {
                if debug {
                    let usage = crate::debug::native::cli::USAGE;
                    [" ", "]", ")", "|"].iter().any(|end| usage.contains(&format!("{word}{end}")))
                } else {
                    usage.contains(&format!("{word} ")) || usage.contains(&format!("{word}]"))
                }
            };
            for word in trimmed.split(|c: char| c.is_whitespace() || "`|[]=,;()".contains(c)) {
                if word.len() > 2 && word.starts_with("--") && word.as_bytes()[2].is_ascii_lowercase() {
                    checked += 1;
                    if !takes(word) {
                        bad.push(format!("{name}: {word}: {line}"));
                    }
                }
            }
        }
    }
    assert!(checked > 40, "the flags were found: {checked}");
    assert!(bad.is_empty(), "flags the program does not take:\n{}", bad.join("\n"));
}

#[test]
fn the_pages_describe_this_program_alone() {
    for (name, text) in pages() {
        for gone in ["python -m", "pytest", "solstice_py", "solstice-py", "pip install", "rust-binary.md"] {
            assert!(!text.contains(gone), "{name} names {gone}");
        }
    }
}

#[test]
fn an_anchor_is_the_heading_as_the_host_spells_it() {
    assert_eq!(anchor(" The `solstice` program"), "the-solstice-program");
    assert_eq!(anchor(" The listeners' address"), "the-listeners-address");
    assert_eq!(anchor(" [machine]"), "machine");
    assert_eq!(anchor(" Snapshots and problem packages"), "snapshots-and-problem-packages");
    assert_eq!(links("see [a](x.md#b), [c](#d) and `[e]` (f)"), ["x.md#b", "#d"]);
}
