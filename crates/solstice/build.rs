//! Stamps the build into the program, for the line a session begins with, `--version` and the
//! manifest a snapshot or a problem package carries: `SOLSTICE_RUSTC` (`rustc -V`),
//! `SOLSTICE_COMMIT` (the revision of the tree it was built from, or "unknown" where there is no
//! git), `SOLSTICE_BRANCH`, `SOLSTICE_DIRTY` ("+dirty" when tracked files differ from the
//! commit), `SOLSTICE_BUILT` (UTC) and `SOLSTICE_PROFILE`.  They are taken when this script
//! runs: when the commit or the index changes, not at every build.  Nothing that names who built
//! it or where -- no user, no host, no path -- is stamped: the program carries what it stamps.

fn run(cmd: &str, args: &[&str]) -> Option<String> {
    let out = solstice_host::process::program(cmd).args(args).output().ok()?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8(out.stdout).ok()?.trim().to_string();
    (!s.is_empty()).then_some(s)
}

fn main() {
    let rustc = std::env::var("RUSTC").unwrap_or_else(|_| "rustc".to_string());
    let version = run(&rustc, &["-V"]).unwrap_or_else(|| "unknown".to_string());
    let dir = std::env::var("CARGO_MANIFEST_DIR").unwrap_or_else(|_| ".".to_string());
    let commit = run("git", &["-C", &dir, "rev-parse", "--short=12", "HEAD"]).unwrap_or_else(|| "unknown".to_string());
    let branch = match run("git", &["-C", &dir, "rev-parse", "--abbrev-ref", "HEAD"]) {
        Some(b) if b == "HEAD" => "detached".to_string(),
        Some(b) => b,
        None => "unknown".to_string(),
    };
    let dirty = match run("git", &["-C", &dir, "status", "--porcelain", "--untracked-files=no"]) {
        Some(_) => "+dirty",
        None => "",
    };
    let built = run("date", &["-u", "+%Y-%m-%dT%H:%MZ"]).unwrap_or_else(|| "unknown".to_string());
    let profile = std::env::var("PROFILE").unwrap_or_else(|_| "unknown".to_string());
    println!("cargo:rustc-env=SOLSTICE_RUSTC={version}");
    println!("cargo:rustc-env=SOLSTICE_COMMIT={commit}");
    println!("cargo:rustc-env=SOLSTICE_BRANCH={branch}");
    println!("cargo:rustc-env=SOLSTICE_DIRTY={dirty}");
    println!("cargo:rustc-env=SOLSTICE_BUILT={built}");
    println!("cargo:rustc-env=SOLSTICE_PROFILE={profile}");
    for path in ["logs/HEAD", "index"] {
        if let Some(found) = run("git", &["-C", &dir, "rev-parse", "--git-path", path]) {
            let p = std::path::Path::new(&found);
            let p = if p.is_absolute() { p.to_path_buf() } else { std::path::Path::new(&dir).join(p) };
            println!("cargo:rerun-if-changed={}", p.display());
        }
    }
    println!("cargo:rerun-if-changed=build.rs");
}
