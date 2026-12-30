//! The install medium: a disc image (ISO 9660 or UDF), and the load source it carries.
//!
//! The install disc is an ISO 9660 volume.  One file in its root directory is the load source (its name
//! is the image profile's `lic_directory_file`): it opens with an IML header (EBCDIC "IMD1"),
//! whose big-endian halfword at +9 is the block, in 512-byte units, of the LID directory.  The
//! LID directory is a 0x20-byte header (the entry count at +2) followed by 32-byte entries:
//!
//! ```text
//!     +0x00 u32  object id          +0x04 u32  block offset (512-byte blocks, from the file)
//!     +0x08 u32  block length       +0x0c bit 0x80  compressed (lz1)
//!     +0x10 u64  load address       +0x18 u32  time, BCD hhmm   +0x1c u32  date, BCD yyyymmdd
//! ```
//!
//! [`Directory`] is the object directory a D-mode IPL places from: objects by id and their
//! bytes (decompressed).
//!
//! A save tape carries the same load source as its first file (the IML header and LID directory
//! of the system it was saved from), in a SIMH-format `.tap` container: each record is
//! `u32 LE length | data | pad to even | u32 LE length`, a tape mark is a zero word.  An image
//! named `.aws` is an AWSTAPE one instead ([`solstice_formats::tape`]): each record a chunk
//! behind a 6-byte header, a tape mark a header alone.  On the
//! tape the directory's block offsets are TAPE BLOCK numbers (the object begins at that record
//! and runs `block length` x 512 bytes across consecutive records); the header and the directory
//! sit in the first records.  [`TapeDirectory`] places from a cartridge the way [`Directory`]
//! places from a disc.
//!
//! A disc may be ISO 9660 or UDF: [`check_disc`] and [`volume_id`] take either; only the load
//! source is read from ISO 9660.

use solstice_host::tool::Tool;
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Component, Path, PathBuf};
use std::rc::Rc;

use solstice_formats::tape as aws;
use solstice_formats::{disc, ebcdic};

use crate::lz1;
use crate::profile::{self, trimmed};

pub const ISO_BLOCK: u64 = 2048;
pub const ISO_PVD_LBA: u64 = 16;
/// EBCDIC "IMD1".
pub const IML_HEADER: [u8; 4] = [0xc9, 0xd4, 0xc4, 0xf1];
pub const IML_BLOCK: u64 = 512;
pub const LID_ENTRY: usize = 32;
pub const LID_ENTRIES_AT: usize = 0x20;
/// EBCDIC "END ": a directory padding entry.
pub const END_MARKER: &str = "c5d5c440";

/// The compressed forms a disc image may be supplied in, by suffix.
pub const COMPRESSED: [&str; 2] = [".bz2", ".gz"];

/// What kind of refusal a [`MediumError`] is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// The file is not an install medium this reader understands.
    Medium,
    /// The disk does not carry what an A or B placement needs.
    NotOnTheLoadSource,
    /// The placed objects do not agree with the description the copy carries of itself.
    NotItsOwnCopy,
    /// The vector object's load table cannot be followed, or names an object whose copy does
    /// not fit its entry.
    NotPlaceable,
}

/// A medium that cannot be read as what it was taken for; the message says why.
#[derive(Clone, Debug, PartialEq)]
pub struct MediumError {
    pub refusal: Refusal,
    pub message: String,
}

impl MediumError {
    pub fn medium(message: impl Into<String>) -> Self {
        MediumError { refusal: Refusal::Medium, message: message.into() }
    }

    pub fn not_on_the_load_source(message: impl Into<String>) -> Self {
        MediumError { refusal: Refusal::NotOnTheLoadSource, message: message.into() }
    }

    pub fn not_placeable(message: impl Into<String>) -> Self {
        MediumError { refusal: Refusal::NotPlaceable, message: message.into() }
    }

    pub fn not_its_own_copy(message: impl Into<String>) -> Self {
        MediumError { refusal: Refusal::NotItsOwnCopy, message: message.into() }
    }
}

impl fmt::Display for MediumError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for MediumError {}

impl From<profile::ProfileError> for MediumError {
    fn from(e: profile::ProfileError) -> Self {
        MediumError::medium(e.0)
    }
}

fn io_error(path: &Path, e: io::Error) -> MediumError {
    MediumError::medium(format!("{}: {e}", path.display()))
}

/// Reads at an offset: a file, or a tape file's records laid end to end.  A read that reaches
/// the end gives what there is.
pub trait ReadAt {
    fn read_at(&mut self, offset: u64, len: usize) -> io::Result<Vec<u8>>;
}

impl<T: Read + Seek> ReadAt for T {
    fn read_at(&mut self, offset: u64, len: usize) -> io::Result<Vec<u8>> {
        self.seek(SeekFrom::Start(offset))?;
        let mut out = Vec::new();
        self.by_ref().take(len as u64).read_to_end(&mut out)?;
        Ok(out)
    }
}

fn be16(b: &[u8], at: usize) -> u64 {
    u16::from_be_bytes([b[at], b[at + 1]]) as u64
}

fn be32(b: &[u8], at: usize) -> u64 {
    u32::from_be_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]]) as u64
}

fn le32(b: &[u8], at: usize) -> u64 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]]) as u64
}

/// The load source directory's build label, whose location its header declares.  It is
/// descriptive only: nothing is chosen by it.
pub fn iml_build_label(fh: &mut dyn ReadAt, base: u64) -> Result<String, MediumError> {
    let header = fh.read_at(base, 12).map_err(|e| MediumError::medium(e.to_string()))?;
    if header.len() < 12 || header[..4] != IML_HEADER {
        return Err(MediumError::medium("the load source does not open with an IMD1 header"));
    }
    let banner = be32(&header, 8) & 0xFF_FFFF;
    if banner == 0 {
        return Err(MediumError::medium("the load source's IMD1 banner offset is zero"));
    }
    let raw = fh.read_at(base + banner * 2 + 0x10, 16).map_err(|e| MediumError::medium(e.to_string()))?;
    if raw.len() != 16 {
        return Err(MediumError::medium("the load source's IMD1 build label is cut short"));
    }
    let text = ebcdic::cp500_decode(&raw).replace('\0', " ");
    Ok(trimmed(&text).to_lowercase())
}

/// The load source's file name on the install medium (the image profile's constant).
pub fn load_source_file() -> &'static str {
    profile::default().medium("lic_directory_file").expect("the shipped role table names the load source's file")
}

// ---- the disc's volume --------------------------------------------------------------------

/// The volume on the disc image `path` -- an ISO 9660 volume descriptor or a UDF volume recognition
/// sequence at block 16, a whole number of 2048-byte blocks -- or, when it is not one, why.
pub fn check_disc(path: &Path) -> Result<disc::Volume, String> {
    let size = std::fs::metadata(path).map_err(|e| e.to_string())?.len();
    let found = File::open(path).and_then(|mut f| disc::volume(&mut f)).map_err(|e| e.to_string())?;
    let Some(volume) = found else {
        return Err(format!("no ISO 9660 or UDF volume descriptor at block {ISO_PVD_LBA}"));
    };
    if size % ISO_BLOCK != 0 {
        return Err(format!("size {size} is not a whole number of {ISO_BLOCK}-byte blocks"));
    }
    Ok(volume)
}

/// The disc's volume identifier (ISO 9660 or UDF), or "?" when the file does not read as one.
pub fn volume_id(path: &Path) -> String {
    match File::open(path).and_then(|mut f| disc::volume(&mut f)) {
        Ok(Some(v)) => v.id,
        _ => "?".to_string(),
    }
}

/// (name, extent, size) of every entry of an ISO 9660 volume's root directory, names as
/// recorded, in the directory's order.
pub fn iso_root(fh: &mut dyn ReadAt) -> Result<Vec<(String, u64, u64)>, MediumError> {
    let cut = || MediumError::medium("the ISO 9660 root directory is cut short");
    let pvd = fh.read_at(ISO_PVD_LBA * ISO_BLOCK, ISO_BLOCK as usize).map_err(|e| MediumError::medium(e.to_string()))?;
    if pvd.get(1..6) != Some(b"CD001") {
        return Err(MediumError::medium(format!("no ISO 9660 volume descriptor at block {ISO_PVD_LBA}")));
    }
    if pvd.len() < 156 + 34 {
        return Err(cut());
    }
    let root = &pvd[156..156 + 34];
    let (ext, size) = (le32(root, 2), le32(root, 10));
    let blocks = (size + ISO_BLOCK - 1) / ISO_BLOCK;
    let d = fh.read_at(ext * ISO_BLOCK, (blocks * ISO_BLOCK) as usize).map_err(|e| MediumError::medium(e.to_string()))?;
    let mut files: Vec<(String, u64, u64)> = Vec::new();
    let mut i = 0usize;
    while i < d.len() {
        let n = d[i] as usize;
        if n == 0 {
            // records never straddle a block
            i = (i / ISO_BLOCK as usize + 1) * ISO_BLOCK as usize;
            continue;
        }
        if i + 33 > d.len() {
            return Err(cut());
        }
        let (fext, fsize) = (le32(&d, i + 2), le32(&d, i + 10));
        let nl = d[i + 32] as usize;
        let name: String = d[(i + 33).min(d.len())..(i + 33 + nl).min(d.len())].iter().map(|b| *b as char).collect();
        match files.iter_mut().find(|(have, ..)| *have == name) {
            Some(slot) => (slot.1, slot.2) = (fext, fsize),
            None => files.push((name, fext, fsize)),
        }
        i += n;
    }
    Ok(files)
}

// ---- compressed disc images ----------------------------------------------------------------

/// The compression suffix of a disc image (".bz2", ".gz"), or `None` for a plain one.
pub fn compression_of(path: &Path) -> Option<&'static str> {
    let low = path.to_string_lossy().to_lowercase();
    COMPRESSED.iter().copied().find(|suffix| low.ends_with(suffix))
}

/// Whether a medium is named by URL (`http://` or `https://`, blank space before it ignored) rather than by path.
pub fn is_url(named: &str) -> bool {
    let head: String = named.trim_start().chars().take(8).collect::<String>().to_ascii_lowercase();
    head.starts_with("http://") || head.starts_with("https://")
}

/// The absolute form of `path`: a leading `~` is the home directory, a relative path is under
/// the working directory, and `.` and `..` are resolved by name.  A URL is not a path and is
/// given back as it is.
pub fn absolute(path: &str) -> PathBuf {
    if is_url(path) {
        return PathBuf::from(path);
    }
    let expanded = PathBuf::from(solstice_host::user::expand_home(path));
    let joined = if expanded.is_absolute() {
        expanded
    } else {
        std::env::current_dir().unwrap_or_default().join(expanded)
    };
    let mut out = PathBuf::new();
    for part in joined.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// What the operator named for a medium: a file, made absolute, or a URL the host fetches into
/// the machine's cache.  It prints as it was given.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Named {
    File(PathBuf),
    Url(String),
}

impl Named {
    /// What `text` names: a URL as it is written, else a file, made absolute.
    pub fn given(text: &str) -> Named {
        if is_url(text) {
            Named::Url(text.to_string())
        } else {
            Named::File(absolute(text))
        }
    }

    /// How the machine's `path` came from what was named, for a description: "  fetched from
    /// URL" or "  decompressed from FILE" ("" when they are the same).
    pub fn via(&self, path: &str) -> String {
        match self {
            _ if self.to_string() == path => String::new(),
            Named::Url(url) => format!("  fetched from {url}"),
            Named::File(file) => format!("  decompressed from {}", file.display()),
        }
    }
}

impl fmt::Display for Named {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Named::File(file) => write!(f, "{}", file.display()),
            Named::Url(url) => f.write_str(url),
        }
    }
}

/// Which declaration named a disc.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Origin {
    /// The boot's command line.
    Cdrom,
    /// The operator's `media load` under the running machine.
    MediaLoad,
    /// A QA pack's media.
    Pack,
}

impl fmt::Display for Origin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Origin::Cdrom => "--cdrom",
            Origin::MediaLoad => "media load",
            Origin::Pack => "the pack",
        })
    }
}

/// The disc in the optical drive: `path` the plain ISO the machine reads (`None`: the drive is
/// empty), `source` what the operator named (a compressed image's own path, or a URL), `origin`
/// the declaration that named it; `note` what was done to give the machine a plain image (none
/// for a plain disc).
#[derive(Clone, Debug, PartialEq)]
pub struct Medium {
    pub path: Option<PathBuf>,
    pub source: Option<Named>,
    pub origin: Origin,
    pub wanted: String,
    pub why: String,
    pub volume: Option<String>,
    pub note: Option<String>,
}

impl Medium {
    fn present(path: PathBuf, origin: Origin, source: Named) -> Medium {
        Medium {
            volume: Some(volume_id(&path)),
            wanted: source.to_string(),
            path: Some(path),
            source: Some(source),
            origin,
            why: String::new(),
            note: None,
        }
    }

    fn absent(origin: Origin, wanted: &str, why: &str) -> Medium {
        Medium {
            path: None,
            source: None,
            origin,
            wanted: wanted.to_string(),
            why: why.to_string(),
            volume: None,
            note: None,
        }
    }

    pub fn describe(&self) -> String {
        match (&self.path, &self.source) {
            (Some(path), source) => {
                let via = source.as_ref().map_or(String::new(), |source| source.via(&path.display().to_string()));
                format!(
                    "{}  volume {}  ({}){via}",
                    path.display(),
                    self.volume.as_deref().filter(|v| !v.is_empty()).unwrap_or("?"),
                    self.origin
                )
            }
            (None, _) => format!(
                "NO DISC -- {} ({}){}",
                if self.wanted.is_empty() { "nothing named" } else { &self.wanted },
                self.origin,
                if self.why.is_empty() { String::new() } else { format!(": {}", self.why) }
            ),
        }
    }

    /// The refusal text for a boot that needs a disc and has none.
    pub fn missing(&self) -> String {
        format!(
            "no install disc: {} {} ({}).  Name one with `boot --cdrom PATH`.",
            if self.wanted.is_empty() { "nothing was named" } else { &self.wanted },
            if self.why.is_empty() { "does not exist" } else { &self.why },
            self.origin
        )
    }
}

/// The host's program that decompresses a `suffix` file to its standard output.
fn decompressor(suffix: &str) -> Tool {
    if suffix == ".bz2" {
        Tool::Bzip2
    } else {
        Tool::Gzip
    }
}

/// The SHA-256 of the file at `path`, in hex.
fn file_sha256(path: &Path) -> io::Result<String> {
    let mut f = File::open(path)?;
    let mut h = solstice_formats::sha256::Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(solstice_formats::sha256::hex(&h.finish()))
}

/// The plain disc image for `path` and what was done to have it: `path` itself, and nothing done,
/// when it is not compressed; otherwise its decompressed copy in `cache_dir`, named by the compressed file's
/// SHA-256, ending `.iso` or `.udf` as the file system it is recorded in, and made once (a later
/// call finds it) through the host's `bzip2 -dc` or `gzip -dc`.  The user's file is only read.  Refused when there is no cache, when the host's program
/// cannot be run or fails, and when the result is not an ISO 9660 or UDF image (nothing is left behind).
pub fn decompressed(path: &Path, cache_dir: Option<&Path>) -> Result<(PathBuf, Option<String>), MediumError> {
    let Some(suffix) = compression_of(path) else { return Ok((path.to_path_buf(), None)) };
    let refuse = |why: String| Err(MediumError::medium(why));
    let Some(cache_dir) = cache_dir else {
        return refuse(format!("{} is compressed and there is no media cache to decompress it into", path.display()));
    };
    std::fs::create_dir_all(cache_dir).map_err(|e| MediumError::medium(format!("{}: the cache {}: {e}", path.display(), cache_dir.display())))?;
    let sha = file_sha256(path).map_err(|e| MediumError::medium(format!("{}: {e}", path.display())))?;
    let cached = |format: disc::Format| cache_dir.join(format!("{sha}{}", format.extension()));
    if let Some(out) = [disc::Format::Iso9660, disc::Format::Udf].map(cached).into_iter().find(|p| p.is_file()) {
        let note = format!("disc {}: the decompressed copy {} (SHA-256 {}) is already in the cache", path.display(), out.display(), &sha[..16]);
        return Ok((out, Some(note)));
    }
    // The copy being made keeps the form its name gives (`.iso` or `.udf`), until it is read to find the one it is in.
    let named = path.to_string_lossy().to_lowercase();
    let form = [disc::Format::Iso9660, disc::Format::Udf]
        .map(disc::Format::extension)
        .into_iter()
        .find(|ext| named.strip_suffix(suffix).is_some_and(|stem| stem.ends_with(ext)))
        .unwrap_or("");
    let tmp = cache_dir.join(format!("{sha}{form}.part{}", std::process::id()));
    let made = (|| -> Result<PathBuf, String> {
        let tool = decompressor(suffix);
        let program = tool.program();
        let dst = File::create(&tmp).map_err(|e| format!("{}: {e}", tmp.display()))?;
        let run = tool
            .command()
            .arg("-dc")
            .arg(path)
            .stdin(std::process::Stdio::null())
            .stdout(dst)
            .stderr(std::process::Stdio::piped())
            .output()
            .map_err(|e| format!("{} is compressed ({suffix}) and {}", path.display(), tool.cannot_run(&e)))?;
        if !run.status.success() {
            let said = String::from_utf8_lossy(&run.stderr).trim().to_string();
            return Err(format!(
                "{} does not decompress: {program} -dc {}{}",
                path.display(),
                run.status,
                if said.is_empty() { String::new() } else { format!(": {said}") }
            ));
        }
        let volume = check_disc(&tmp).map_err(|why| format!("{} decompressed to something that is not an ISO 9660 or UDF image: {why}", path.display()))?;
        let out = cached(volume.format);
        std::fs::rename(&tmp, &out).map_err(|e| format!("{}: {e}", out.display()))?;
        Ok(out)
    })();
    let out = match made {
        Ok(out) => out,
        Err(why) => {
            let _ = std::fs::remove_file(&tmp);
            return refuse(why);
        }
    };
    let note = format!("disc {}: decompressed once to {} (SHA-256 {} of the compressed file)", path.display(), out.display(), &sha[..16]);
    Ok((out, Some(note)))
}

// ---- media named by URL ----------------------------------------------------------------------

/// `s` with each `%XX` escape decoded (one that is not two hex digits is kept as written).
fn percent_decoded(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let hex = |c: u8| (c as char).to_digit(16);
        match (b[i], b.get(i + 1).copied().and_then(hex), b.get(i + 2).copied().and_then(hex)) {
            (b'%', Some(hi), Some(lo)) => {
                out.push((hi * 16 + lo) as u8);
                i += 3;
            }
            (c, ..) => {
                out.push(c);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The file name a URL names: the last segment of its path, decoded, without the query or the
/// fragment ("medium" when the path has none).  A disc's compression is read from it.
fn url_file_name(url: &str) -> String {
    let path = url.split(['?', '#']).next().unwrap_or("");
    let name = percent_decoded(path.rsplit('/').next().unwrap_or(""));
    if name.is_empty() {
        "medium".to_string()
    } else {
        name
    }
}

/// `url` as the fetcher takes it: blank space at the ends (a pasted newline) dropped, and a
/// space inside written `%20`, since one is never part of a URL.
fn cleaned_url(url: &str) -> String {
    url.trim().replace(' ', "%20")
}

/// The host's program that fetches a URL.
const FETCHER: Tool = Tool::Curl;

/// The local copy of the medium at `url` and what was done to have it: fetched once, by the
/// host's `curl`, into `cache_dir`, named by the URL's SHA-256 and its file name (a later call
/// finds it).  The copy is read-only: it stays what the URL served, and a cartridge named by URL
/// is a write-protected cartridge.  Refused when there is no cache, when the host's `curl` cannot
/// be run, and when the fetch fails (nothing is left behind).
pub fn fetched(url: &str, cache_dir: Option<&Path>) -> Result<(PathBuf, String), MediumError> {
    let url = &cleaned_url(url);
    let refuse = |why: String| Err(MediumError::medium(why));
    let Some(cache_dir) = cache_dir else {
        return refuse(format!("{url}: a medium named by URL is fetched into the media cache, and there is none"));
    };
    std::fs::create_dir_all(cache_dir).map_err(|e| MediumError::medium(format!("{url}: the cache {}: {e}", cache_dir.display())))?;
    let sha = solstice_formats::sha256::hex(&solstice_formats::sha256::digest(url.as_bytes()));
    let out = cache_dir.join(format!("{sha}-{}", url_file_name(url)));
    if out.is_file() {
        let note = format!("medium {url}: the fetched copy {} is already in the cache", out.display());
        return Ok((out, note));
    }
    let tmp = cache_dir.join(format!("{sha}.part{}", std::process::id()));
    let made = (|| -> Result<u64, String> {
        let run = FETCHER
            .command()
            .args(["--fail", "--silent", "--show-error", "--location", "--retry", "3", "--connect-timeout", "30", "--output"])
            .arg(&tmp)
            .arg(url)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped())
            .output()
            .map_err(|e| format!("{url} is named by URL and {}", FETCHER.cannot_run(&e)))?;
        if !run.status.success() {
            let said = String::from_utf8_lossy(&run.stderr).trim().to_string();
            return Err(format!("{url} does not fetch: {} {}{}", FETCHER.program(), run.status, if said.is_empty() { String::new() } else { format!(": {said}") }));
        }
        let meta = std::fs::metadata(&tmp).map_err(|e| format!("{}: {e}", tmp.display()))?;
        let mut keep = meta.permissions();
        keep.set_readonly(true);
        std::fs::set_permissions(&tmp, keep).map_err(|e| format!("{}: {e}", tmp.display()))?;
        std::fs::rename(&tmp, &out).map_err(|e| format!("{}: {e}", out.display()))?;
        Ok(meta.len())
    })();
    match made {
        Ok(bytes) => Ok((out.clone(), format!("medium {url}: fetched once to {} ({bytes} bytes, read-only)", out.display()))),
        Err(why) => {
            let _ = std::fs::remove_file(&tmp);
            refuse(why)
        }
    }
}

/// The file the tape unit is to hold for the cartridge `named`: a URL's fetched copy (and the
/// note of the fetch), or the file itself, with no note.
pub fn cartridge(named: &Named, cache_dir: Option<&Path>) -> Result<(PathBuf, Option<String>), MediumError> {
    match named {
        Named::Url(url) => fetched(url, cache_dir).map(|(local, note)| (local, Some(note))),
        Named::File(file) => Ok((file.clone(), None)),
    }
}

/// What a fetched file that is not a medium looks like, for the refusal: its size, and whether
/// it is an HTML page (a directory index or an error page, not a disc image).
fn fetched_looks_like(path: &Path) -> String {
    let bytes = std::fs::metadata(path).map_or(0, |m| m.len());
    let mut head = vec![0u8; 512];
    let n = File::open(path).and_then(|mut f| f.read(&mut head)).unwrap_or(0);
    let text = String::from_utf8_lossy(&head[..n]).to_ascii_lowercase();
    let html = text.contains("<html") || text.contains("<!doctype html");
    format!(
        "the URL served {bytes} bytes{}",
        if html { ", an HTML page (a directory index or an error page, not a disc image)" } else { "" }
    )
}

/// The [`Medium`] for a declared disc `named` (`None`: the drive is empty): a file, or a URL
/// fetched into the cache.  A fetched file that is not a disc is refused, saying what it is,
/// and the copy is not kept.
pub fn resolve(named: Option<&Named>, origin: Origin, cache_dir: Option<&Path>) -> Medium {
    let Some(named) = named else {
        return Medium::absent(origin, "no disc was named --", "the optical drive is empty");
    };
    let wanted = named.to_string();
    let (path, fetch_note) = match named {
        Named::Url(url) => match fetched(url, cache_dir) {
            Ok((local, note)) => (local, Some(note)),
            Err(e) => return Medium::absent(origin, &wanted, &e.message),
        },
        Named::File(file) => (file.clone(), None),
    };
    if !path.exists() {
        return Medium::absent(origin, &wanted, "does not exist");
    }
    let refuse = |why: String| match named {
        Named::Url(_) => {
            let looks = fetched_looks_like(&path);
            let _ = std::fs::remove_file(&path);
            Medium::absent(origin, &wanted, &format!("{why} -- {looks}; the fetched copy is not kept"))
        }
        Named::File(_) => Medium::absent(origin, &wanted, &why),
    };
    let (plain, note) = match decompressed(&path, cache_dir) {
        Ok(plain) => plain,
        Err(e) => return refuse(e.message),
    };
    let notes: Vec<String> = [fetch_note, note].into_iter().flatten().collect();
    let note = (!notes.is_empty()).then(|| notes.join("; "));
    match check_disc(&plain) {
        Ok(_) => Medium { note, ..Medium::present(plain, origin, named.clone()) },
        Err(why) => refuse(why),
    }
}

// ---- the load source on the disc --------------------------------------------------------------

/// `v` as `digits` BCD digits, or "" when a digit is not decimal.
fn bcd(v: u64, digits: usize) -> String {
    let s = format!("{v:0digits$x}");
    if s.bytes().all(|c| c.is_ascii_digit()) {
        s
    } else {
        String::new()
    }
}

/// One directory entry: where the object sits on the medium and where it loads.
#[derive(Clone, Debug, PartialEq)]
pub struct Obj {
    pub obj_id: String,
    pub byte_off: u64,
    pub byte_len: u64,
    pub load_addr: u64,
    pub compressed: bool,
    pub date: String,
    pub time: String,
}

impl Obj {
    pub fn new(obj_id: &str, byte_off: u64, byte_len: u64, load_addr: u64, compressed: bool) -> Obj {
        // a sign-extended 32-bit load address
        let load_addr = if load_addr >> 32 == 0xFFFF_FFFF { load_addr & 0xFFFF_FFFF } else { load_addr };
        Obj {
            obj_id: obj_id.to_string(),
            byte_off,
            byte_len,
            load_addr,
            compressed,
            date: String::new(),
            time: String::new(),
        }
    }

    /// The extent in the load-source address map (load addresses are spaced by the size on the
    /// medium).
    pub fn end(&self) -> u64 {
        self.load_addr + self.byte_len
    }
}

/// (build label, objects) of the load source that opens at `base` of the stream `fh`: the IML
/// header, then the LID directory at the block the header names.  The build label is `None`
/// when the header does not lead to one; nothing depends on it.  `at(block)` is the stream
/// offset of a directory block number (a disc counts 512-byte units from the file; a tape counts
/// its records); `where_` names the medium in a refusal.
fn read_lid_directory(
    fh: &mut dyn ReadAt, base: u64, at: &dyn Fn(u64) -> Result<u64, MediumError>, where_: &str,
) -> Result<(Option<String>, Vec<Obj>), MediumError> {
    let io = |e: io::Error| MediumError::medium(format!("{where_}: {e}"));
    let hdr = fh.read_at(base, 11).map_err(io)?;
    if hdr.get(..4) != Some(&IML_HEADER[..]) {
        let found: String = hdr.iter().take(4).map(|b| format!("{b:02x}")).collect();
        return Err(MediumError::medium(format!("{where_} does not open with the IML header (found {found})")));
    }
    let build_label = iml_build_label(fh, base).ok();
    if hdr.len() < 11 {
        return Err(MediumError::medium(format!("{where_}: the IML header is cut short")));
    }
    let dblk = be16(&hdr, 9);
    let dir_at = at(dblk)?;
    let head = fh.read_at(dir_at, LID_ENTRIES_AT).map_err(io)?;
    if head.len() < 4 {
        return Err(MediumError::medium(format!("{where_}: the LID directory's header is cut short")));
    }
    let count = be16(&head, 2) as usize;
    let raw = fh.read_at(dir_at + LID_ENTRIES_AT as u64, count * LID_ENTRY).map_err(io)?;
    if raw.len() != count * LID_ENTRY {
        return Err(MediumError::medium(format!(
            "{where_}: the LID directory is cut short ({} of {count} entries)",
            raw.len() / LID_ENTRY
        )));
    }
    let mut objs = Vec::with_capacity(count);
    for e in raw.chunks_exact(LID_ENTRY) {
        let (oid, blk_off, blk_len) = (be32(e, 0), be32(e, 4), be32(e, 8));
        let la = (be32(e, 16) << 32) | be32(e, 20);
        let (t, dt) = (be32(e, 24), be32(e, 28));
        let (d8, t4) = (bcd(dt, 8), bcd(t, 4));
        let mut o = Obj::new(&format!("{oid:08x}"), at(blk_off)?, blk_len * IML_BLOCK, la, e[12] & 0x80 != 0);
        if !d8.is_empty() {
            o.date = format!("{}-{}-{}", &d8[..4], &d8[4..6], &d8[6..]);
        }
        if !t4.is_empty() {
            o.time = format!("{}:{}", &t4[..2], &t4[2..]);
        }
        objs.push(o);
    }
    Ok((build_label, objs))
}

/// The load source on an install disc: its file, where the file is, and what it holds, with
/// every `Obj::byte_off` absolute in the ISO.
#[derive(Clone, Debug, PartialEq)]
pub struct DiscLoadSource {
    pub name: String,
    pub base: u64,
    pub size: u64,
    pub build_label: Option<String>,
    pub objs: Vec<Obj>,
}

/// The load source in the root directory of the disc `iso_path`.
pub fn lid_directory(iso_path: &Path) -> Result<DiscLoadSource, MediumError> {
    let want = load_source_file();
    let mut fh = File::open(iso_path).map_err(|e| io_error(iso_path, e))?;
    let files = iso_root(&mut fh)?;
    let stem = |n: &str| {
        let upper = n.to_uppercase();
        upper.split('.').next().unwrap_or("").split(';').next().unwrap_or("").to_string()
    };
    let Some((name, ext, size)) = files.iter().find(|(n, ..)| stem(n) == want) else {
        return Err(MediumError::medium(format!(
            "{}: no {want} in the disc's root directory ({} entries) -- not an install disc with a load source",
            iso_path.display(),
            files.len()
        )));
    };
    let base = ext * ISO_BLOCK;
    let where_ = format!("{}: {name}", iso_path.display());
    let (build_label, objs) = read_lid_directory(&mut fh, base, &|blk| Ok(base + blk * IML_BLOCK), &where_)?;
    Ok(DiscLoadSource { name: name.clone(), base, size: *size, build_label, objs })
}

/// A load source's objects, as a placement reads them: by id, by the load address that covers
/// an address, and their bytes.
pub trait ObjectDirectory {
    /// The objects, in the directory's order.
    fn objects(&self) -> &[Obj];
    /// The object's resident bytes.
    fn read(&self, o: &Obj) -> Result<Rc<Vec<u8>>, MediumError>;
    /// Where function-name tables may be kept (keyed by content).
    fn cache_dir(&self) -> Option<&Path>;
    fn describe(&self) -> String;
    /// What the medium is, as a refusal names it.
    fn medium_name(&self) -> &str {
        "install disc"
    }

    /// The segment the object is kept in on an installed load source, as its load address says:
    /// the top byte of a 32-bit load address.  `None` for an object whose load address lies past
    /// 32 bits (the bss reservation, kept in no segment).
    fn segment(&self, obj_id: &str) -> Option<u64> {
        let la = self.get(obj_id).ok()?.load_addr;
        (la >> 32 == 0).then_some(la >> 24)
    }

    /// What was placed from where, one line per object, when the directory says more than its
    /// objects do.
    fn lines(&self) -> Vec<String> {
        Vec::new()
    }

    /// (object id, where the placed copy keeps it, bytes) of every object the function-name
    /// tables are built from, when they are keyed otherwise than the objects are (`None`: the
    /// objects themselves, by their load addresses).
    fn copies(&self) -> Result<Option<Copies>, MediumError> {
        Ok(None)
    }

    /// Beside [`ObjectDirectory::copies`], the objects that hold the descriptors `wanted` names
    /// (descriptor address -> the low 24 bits of the first and last instruction addresses of the
    /// function a traceback record points there from), keyed the same way and read for those
    /// names only.  An object where no descriptor names its function, or that cannot be read, is
    /// left out: its functions are not named.
    fn descriptor_copies(&self, wanted: &BTreeMap<u64, (u64, u64)>) -> Result<Copies, MediumError> {
        let _ = wanted;
        Ok(Vec::new())
    }

    /// The object `obj_id` (a later entry of the same id stands for an earlier one).
    fn get(&self, obj_id: &str) -> Result<&Obj, MediumError> {
        let id = obj_id.to_lowercase();
        self.objects()
            .iter()
            .rev()
            .find(|o| o.obj_id == id)
            .ok_or_else(|| MediumError::medium(format!("no object {obj_id} in the load source's directory")))
    }

    /// The object whose extent covers the load address `addr`: the lowest-based one whose base
    /// is at or below it, when the address is inside it.
    fn covering(&self, addr: u64) -> Option<&Obj> {
        covering(self.objects(), addr)
    }
}

/// " build LABEL" for a describe(), when the medium's label was read.
fn build(label: &Option<String>) -> String {
    label.as_deref().map_or_else(String::new, |b| format!(" build {b}"))
}

/// (object id, where the copy is kept, bytes) of a load source's copies.
pub type Copies = Vec<(String, u64, Vec<u8>)>;

/// See [`ObjectDirectory::covering`].
pub fn covering(objs: &[Obj], addr: u64) -> Option<&Obj> {
    let mut found: Option<&Obj> = None;
    for o in objs {
        if o.load_addr <= addr && addr < o.end() && found.map_or(true, |f| o.load_addr < f.load_addr) {
            found = Some(o);
        }
    }
    found
}

/// The objects a directory keeps: every entry but the padding ones and the empty ones.
fn kept(objs: Vec<Obj>) -> Vec<Obj> {
    objs.into_iter().filter(|o| o.obj_id != END_MARKER && o.byte_len != 0).collect()
}

fn read_object(fh: &mut dyn ReadAt, o: &Obj, where_: &Path) -> Result<Vec<u8>, MediumError> {
    let blob = fh.read_at(o.byte_off, o.byte_len as usize).map_err(|e| io_error(where_, e))?;
    if o.compressed {
        lz1::decode_object(&blob).map(|(data, _declared)| data).map_err(|e| MediumError::medium(e.0))
    } else {
        Ok(blob)
    }
}

/// The load source's object directory on an install disc.
#[derive(Debug)]
pub struct Directory {
    pub image_path: PathBuf,
    /// (file name, byte base, byte size) of the load source in the ISO.
    pub load_source: (String, u64, u64),
    pub build_label: Option<String>,
    pub cache_dir: Option<PathBuf>,
    objs: Vec<Obj>,
    raw: RefCell<HashMap<String, Rc<Vec<u8>>>>,
}

impl Directory {
    pub fn new(iso: &Path, cache_dir: Option<&Path>) -> Result<Directory, MediumError> {
        let ls = lid_directory(iso)?;
        Ok(Directory {
            image_path: iso.to_path_buf(),
            load_source: (ls.name, ls.base, ls.size),
            build_label: ls.build_label,
            cache_dir: cache_dir.map(Path::to_path_buf),
            objs: kept(ls.objs),
            raw: RefCell::new(HashMap::new()),
        })
    }
}

impl ObjectDirectory for Directory {
    fn objects(&self) -> &[Obj] {
        &self.objs
    }

    fn cache_dir(&self) -> Option<&Path> {
        self.cache_dir.as_deref()
    }

    fn describe(&self) -> String {
        format!(
            "the load source {}{} on {} ({} objects)",
            self.load_source.0,
            build(&self.build_label),
            self.image_path.display(),
            self.objs.len()
        )
    }

    fn read(&self, o: &Obj) -> Result<Rc<Vec<u8>>, MediumError> {
        if let Some(got) = self.raw.borrow().get(&o.obj_id) {
            return Ok(got.clone());
        }
        let mut fh = File::open(&self.image_path).map_err(|e| io_error(&self.image_path, e))?;
        let data = Rc::new(read_object(&mut fh, o, &self.image_path)?);
        self.raw.borrow_mut().insert(o.obj_id.clone(), data.clone());
        Ok(data)
    }
}

// ---- the load source on a save tape -------------------------------------------------------------

/// (offset of the data, length) of the records of file `index` of a SIMH-format tape image (an
/// AWSTAPE one when named `.aws`): the records between tape marks `2 * index + 1` and
/// `2 * index + 2` (the file's labels sit before its first mark).  The walk is the tape unit's
/// own ([`aws::Walker`]), taken no further than the file's end; refused when the container is
/// not one, or when a record is in more than one AWSTAPE chunk (a save tape's blocks are at
/// most 32,760 bytes).
pub fn tape_file_records(tap_path: &Path, index: usize) -> Result<Vec<(u64, u64)>, MediumError> {
    // the walk's own refusals name the file
    let refused = |e: io::Error| match e.kind() {
        io::ErrorKind::InvalidData => MediumError::medium(e.to_string()),
        _ => io_error(tap_path, e),
    };
    let want_after = 2 * index + 1;
    let mut marks = 0;
    let mut out = Vec::new();
    for r in aws::Walker::open(tap_path).map_err(refused)? {
        match r.map_err(refused)? {
            aws::Record::Mark(_) => {
                marks += 1;
                if marks > want_after {
                    return Ok(out);
                }
            }
            aws::Record::Data(b) if marks == want_after => out.push(b.whole(tap_path).map_err(refused)?),
            aws::Record::Data(_) => {}
        }
    }
    Err(MediumError::medium(format!("{}: the tape ends before file {} does ({marks} tape mark(s))", tap_path.display(), index + 1)))
}

/// (volume id, file id of the first file) out of the VOL1 and HDR1 labels that open a
/// standard-labeled tape ("" for a label that is not there).
pub fn tape_volume_labels(tap_path: &Path) -> Result<(String, String), MediumError> {
    let mut fh = File::open(tap_path).map_err(|e| io_error(tap_path, e))?;
    let (mut vol, mut fid) = (String::new(), String::new());
    let mut pos = 0u64;
    for _ in 0..3 {
        // an 80-byte record's data, and where the next record's header is
        let (data_at, next) = if aws::is_aws(tap_path) {
            let h = fh.read_at(pos, aws::HEADER).map_err(|e| io_error(tap_path, e))?;
            let Ok(h) = <[u8; aws::HEADER]>::try_from(h.as_slice()) else { break };
            let h = aws::Header::decode(&h);
            if h.len != 80 || h.flags & (aws::NEW | aws::MARK | aws::END) != aws::NEW | aws::END {
                break;
            }
            (pos + aws::HEADER as u64, pos + aws::HEADER as u64 + 80)
        } else {
            let word = fh.read_at(pos, 4).map_err(|e| io_error(tap_path, e))?;
            if word.len() < 4 || le32(&word, 0) & 0x00FF_FFFF != 80 {
                break;
            }
            (pos + 4, pos + 4 + 80 + 4)
        };
        let lab: Vec<char> = ebcdic::cp037_decode(&fh.read_at(data_at, 80).map_err(|e| io_error(tap_path, e))?).chars().collect();
        let field = |lo: usize, hi: usize| -> String {
            let text: String = lab[lo.min(lab.len())..hi.min(lab.len())].iter().collect();
            trimmed(&text).to_string()
        };
        match lab.iter().take(4).collect::<String>().as_str() {
            "VOL1" => vol = field(4, 10),
            "HDR1" => fid = field(4, 21),
            _ => {}
        }
        pos = next;
    }
    Ok((vol, fid))
}

/// One tape file's records, laid end to end and read in the file's own byte offsets, whichever
/// records they fall in.
pub struct TapeStream {
    tap_path: PathBuf,
    records: Vec<(u64, u64)>,
    starts: Vec<u64>,
    fh: File,
}

impl TapeStream {
    pub fn open(tap_path: &Path, records: &[(u64, u64)]) -> Result<TapeStream, MediumError> {
        let mut starts = vec![0u64];
        for (_off, n) in records {
            starts.push(starts[starts.len() - 1] + n);
        }
        Ok(TapeStream {
            tap_path: tap_path.to_path_buf(),
            records: records.to_vec(),
            starts,
            fh: File::open(tap_path).map_err(|e| io_error(tap_path, e))?,
        })
    }

    pub fn size(&self) -> u64 {
        self.starts[self.starts.len() - 1]
    }

    /// The stream offset where tape record `block` of the file begins.
    pub fn block_offset(&self, block: u64) -> Result<u64, MediumError> {
        if block as usize >= self.records.len() {
            return Err(MediumError::medium(format!(
                "{}: block {block} is past the file's {} records",
                self.tap_path.display(),
                self.records.len()
            )));
        }
        Ok(self.starts[block as usize])
    }
}

impl ReadAt for TapeStream {
    fn read_at(&mut self, offset: u64, len: usize) -> io::Result<Vec<u8>> {
        let mut out = Vec::new();
        let mut pos = offset;
        let mut n = len as u64;
        while n > 0 && pos < self.size() {
            // the record `pos` falls in: the last start <= pos
            let at = self.starts[..self.records.len()].partition_point(|s| *s <= pos) - 1;
            let (off, ln) = self.records[at];
            let skip = pos - self.starts[at];
            let take = n.min(ln - skip);
            if take == 0 {
                break;
            }
            out.extend_from_slice(&self.fh.read_at(off + skip, take as usize)?);
            pos += take;
            n -= take;
        }
        Ok(out)
    }
}

/// The load source that is the first file of a save tape, with every `Obj::byte_off` an offset
/// in that file's byte stream.
#[derive(Clone, Debug, PartialEq)]
pub struct TapeLoadSource {
    pub volume: String,
    pub file_id: String,
    pub records: Vec<(u64, u64)>,
    pub build_label: Option<String>,
    pub objs: Vec<Obj>,
}

pub fn tape_lid_directory(tap_path: &Path) -> Result<TapeLoadSource, MediumError> {
    let (volume, file_id) = tape_volume_labels(tap_path)?;
    let records = tape_file_records(tap_path, 0)?;
    if records.is_empty() {
        return Err(MediumError::medium(format!("{}: the first tape file has no records", tap_path.display())));
    }
    let offsets = TapeStream::open(tap_path, &records)?;
    let mut fh = TapeStream::open(tap_path, &records)?;
    let where_ = format!(
        "{}: file 1 ({})",
        tap_path.display(),
        if file_id.is_empty() { "unlabeled" } else { &file_id }
    );
    let (build_label, objs) = read_lid_directory(&mut fh, 0, &|blk| offsets.block_offset(blk), &where_)?;
    Ok(TapeLoadSource { volume, file_id, records, build_label, objs })
}

/// The load source's object directory on a save tape: file 1 of the cartridge.
#[derive(Debug)]
pub struct TapeDirectory {
    pub image_path: PathBuf,
    pub records: Vec<(u64, u64)>,
    /// (file id, 0, byte size) of the load source on the tape.
    pub load_source: (String, u64, u64),
    pub volume: String,
    pub build_label: Option<String>,
    pub cache_dir: Option<PathBuf>,
    objs: Vec<Obj>,
    raw: RefCell<HashMap<String, Rc<Vec<u8>>>>,
}

impl TapeDirectory {
    pub fn new(tap_path: &Path, cache_dir: Option<&Path>) -> Result<TapeDirectory, MediumError> {
        let ls = tape_lid_directory(tap_path)?;
        let size = ls.records.iter().map(|(_off, n)| n).sum();
        Ok(TapeDirectory {
            image_path: tap_path.to_path_buf(),
            load_source: (if ls.file_id.is_empty() { "file 1".to_string() } else { ls.file_id }, 0, size),
            records: ls.records,
            volume: ls.volume,
            build_label: ls.build_label,
            cache_dir: cache_dir.map(Path::to_path_buf),
            objs: kept(ls.objs),
            raw: RefCell::new(HashMap::new()),
        })
    }
}

impl ObjectDirectory for TapeDirectory {
    fn objects(&self) -> &[Obj] {
        &self.objs
    }

    fn cache_dir(&self) -> Option<&Path> {
        self.cache_dir.as_deref()
    }

    fn medium_name(&self) -> &str {
        "SAVSYS tape"
    }

    fn describe(&self) -> String {
        format!(
            "the load source {}{} on tape volume {}, {} ({} objects in {} records)",
            self.load_source.0,
            build(&self.build_label),
            if self.volume.is_empty() { "?" } else { &self.volume },
            self.image_path.display(),
            self.objs.len(),
            self.records.len()
        )
    }

    fn read(&self, o: &Obj) -> Result<Rc<Vec<u8>>, MediumError> {
        if let Some(got) = self.raw.borrow().get(&o.obj_id) {
            return Ok(got.clone());
        }
        let mut fh = TapeStream::open(&self.image_path, &self.records)?;
        let data = Rc::new(read_object(&mut fh, o, &self.image_path)?);
        self.raw.borrow_mut().insert(o.obj_id.clone(), data.clone());
        Ok(data)
    }
}

/// Media the tests build: a disc with a load source in its root, a save tape.
#[cfg(test)]
pub(crate) mod testing {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    static SEQ: AtomicU32 = AtomicU32::new(0);

    /// A file name of this test's own in the host's temporary directory.
    pub fn temp_path(tag: &str) -> PathBuf {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!("solstice-media-{tag}-{}-{nanos}-{n}", std::process::id()))
    }

    /// A load source file: the IML header, the LID directory at block 2 with the build label in
    /// its header, then each object's bytes at the block its entry names.  `objects` is
    /// (id, load address, bytes on the medium, compressed).
    pub fn load_source(label: &str, objects: &[(&str, u64, Vec<u8>, bool)]) -> Vec<u8> {
        let mut f = vec![0u8; 1024];
        f[..4].copy_from_slice(&IML_HEADER);
        // the banner offset (the u32 at +8, masked to 24 bits, in halfwords) puts the label at
        // +0x10 of the directory's own header; the halfword at +9 names the directory's block
        f[8] = 0xff;
        f[9..11].copy_from_slice(&2u16.to_be_bytes());
        let mut dir = vec![0u8; 0x20];
        dir[2..4].copy_from_slice(&(objects.len() as u16).to_be_bytes());
        let padded = format!("{:<16}", label.to_uppercase());
        dir[0x10..0x20].copy_from_slice(&padded.bytes().map(|b| ebcdic::cp037_byte(b as char).unwrap()).collect::<Vec<u8>>());
        let dir_blocks = (0x20 + 32 * objects.len() + 511) / 512;
        let mut block = 2 + dir_blocks;
        let mut body = Vec::new();
        for (oid, la, bytes, compressed) in objects {
            let blocks = (bytes.len() + 511) / 512;
            let mut e = [0u8; 32];
            e[..4].copy_from_slice(&u32::from_str_radix(oid, 16).unwrap().to_be_bytes());
            e[4..8].copy_from_slice(&(block as u32).to_be_bytes());
            e[8..12].copy_from_slice(&(blocks as u32).to_be_bytes());
            e[12] = if *compressed { 0x80 } else { 0 };
            e[16..24].copy_from_slice(&(0xFFFF_FFFF_0000_0000u64 | la).to_be_bytes());
            e[24..28].copy_from_slice(&0x1234u32.to_be_bytes());
            e[28..32].copy_from_slice(&0x2000_0102u32.to_be_bytes());
            dir.extend_from_slice(&e);
            let mut padded = bytes.clone();
            padded.resize(blocks * 512, 0);
            body.extend_from_slice(&padded);
            block += blocks;
        }
        dir.resize(dir_blocks * 512, 0);
        f.extend_from_slice(&dir);
        f.extend_from_slice(&body);
        f
    }

    /// An ISO 9660 image named `volume` whose root directory holds `files`.
    pub fn iso(volume: &str, files: &[(&str, &[u8])]) -> Vec<u8> {
        let block = ISO_BLOCK as usize;
        let mut image = vec![0u8; 18 * block];
        let mut root = Vec::new();
        let mut next = 19usize;
        let mut bodies = Vec::new();
        for (name, data) in files {
            let mut rec = vec![0u8; 33 + name.len() + (1 - name.len() % 2)];
            rec[0] = rec.len() as u8;
            rec[2..6].copy_from_slice(&(next as u32).to_le_bytes());
            rec[10..14].copy_from_slice(&(data.len() as u32).to_le_bytes());
            rec[32] = name.len() as u8;
            rec[33..33 + name.len()].copy_from_slice(name.as_bytes());
            root.extend_from_slice(&rec);
            let blocks = (data.len() + block - 1) / block;
            let mut body = data.to_vec();
            body.resize(blocks * block, 0);
            bodies.push(body);
            next += blocks;
        }
        let pvd = 16 * block;
        image[pvd] = 1;
        image[pvd + 1..pvd + 6].copy_from_slice(b"CD001");
        let id = format!("{volume:<32}");
        image[pvd + 40..pvd + 72].copy_from_slice(id.as_bytes());
        image[pvd + 156 + 2..pvd + 156 + 6].copy_from_slice(&18u32.to_le_bytes());
        image[pvd + 156 + 10..pvd + 156 + 14].copy_from_slice(&(root.len() as u32).to_le_bytes());
        root.resize(block, 0);
        image.extend_from_slice(&root);
        for body in bodies {
            image.extend_from_slice(&body);
        }
        image
    }

    /// One tape record, framed.
    pub fn record(data: &[u8]) -> Vec<u8> {
        let n = (data.len() as u32).to_le_bytes();
        let mut v = n.to_vec();
        v.extend_from_slice(data);
        if data.len() % 2 == 1 {
            v.push(0);
        }
        v.extend_from_slice(&n);
        v
    }

    fn label(text: &str) -> Vec<u8> {
        record(&ebcdic::cp037_encode(&format!("{text:<80}")).unwrap())
    }

    /// A standard-labeled tape whose first file is `records`.
    pub fn tape(volume: &str, file_id: &str, records: &[Vec<u8>]) -> Vec<u8> {
        let mut t = Vec::new();
        t.extend_from_slice(&label(&format!("VOL1{volume:<6}")));
        t.extend_from_slice(&label(&format!("HDR1{file_id:<17}{volume:<6}00010001")));
        t.extend_from_slice(&label("HDR2U32760"));
        t.extend_from_slice(&[0; 4]);
        for r in records {
            t.extend_from_slice(&record(r));
        }
        t.extend_from_slice(&[0; 12]);
        t
    }

    /// The same volume as an AWSTAPE image: each record one chunk, every header naming the
    /// chunk before it.
    pub fn aws_tape(volume: &str, file_id: &str, records: &[Vec<u8>]) -> Vec<u8> {
        use solstice_formats::tape::{Header, END, MARK, NEW};
        fn put(t: &mut Vec<u8>, prev: &mut u16, data: &[u8]) {
            t.extend_from_slice(&Header::encode(data.len() as u16, *prev, NEW | END));
            t.extend_from_slice(data);
            *prev = data.len() as u16;
        }
        let mut t = Vec::new();
        let mut prev = 0u16;
        let text = |s: &str| ebcdic::cp037_encode(&format!("{s:<80}")).unwrap();
        put(&mut t, &mut prev, &text(&format!("VOL1{volume:<6}")));
        put(&mut t, &mut prev, &text(&format!("HDR1{file_id:<17}{volume:<6}00010001")));
        put(&mut t, &mut prev, &text("HDR2U32760"));
        t.extend_from_slice(&Header::encode(0, prev, MARK));
        prev = 0;
        for r in records {
            put(&mut t, &mut prev, r);
        }
        // the file's closing mark and the two that end the volume, as `tape` writes them
        t.extend_from_slice(&Header::encode(0, prev, MARK));
        t.extend_from_slice(&Header::encode(0, 0, MARK));
        t.extend_from_slice(&Header::encode(0, 0, MARK));
        t
    }
}

#[cfg(test)]
mod tests {
    use super::testing::*;
    use super::*;

    /// A clean path from the root, as this host has it: `/a/b` as given on a Unix host, on the
    /// current drive on Windows (`C:\a\b`), where a path without a drive is not absolute.
    fn on_host(path: &str) -> String {
        absolute(path).display().to_string()
    }
    use crate::lz1::testing as lz;

    const LABEL: &str = "v9r9m00000.0.00";

    fn write(tag: &str, bytes: &[u8]) -> PathBuf {
        let path = temp_path(tag);
        std::fs::write(&path, bytes).unwrap();
        path
    }

    #[test]
    fn a_discs_object_is_kept_in_the_segment_its_load_address_names() {
        let objs = vec![Obj::new("80900701", 0, 0x10, 0x9102_0000, false), Obj::new("80900818", 0, 0x10, 0x2_4A00_0000, false)];
        let d = Directory {
            image_path: PathBuf::new(),
            load_source: (String::new(), 0, 0),
            build_label: None,
            cache_dir: None,
            objs,
            raw: RefCell::new(HashMap::new()),
        };
        assert_eq!((d.segment("80900701"), d.segment("80900818"), d.segment("80900999")), (Some(0x91), None, None));
        assert_eq!(d.medium_name(), "install disc");
        assert!(d.lines().is_empty() && d.copies().unwrap().is_none());
    }

    #[test]
    fn the_build_labels_location_comes_from_the_header() {
        let mut raw = vec![0u8; 0x900];
        raw[..4].copy_from_slice(&IML_HEADER);
        raw[8..12].copy_from_slice(&0x400u32.to_be_bytes());
        raw[0x810..0x81f].copy_from_slice(&ebcdic::cp037_encode("v4r4m01204.0.03").unwrap());
        assert_eq!(iml_build_label(&mut io::Cursor::new(raw.clone()), 0).unwrap(), "v4r4m01204.0.03");
        raw[9..12].fill(0);
        assert!(iml_build_label(&mut io::Cursor::new(raw.clone()), 0).unwrap_err().message.contains("banner offset is zero"));
        raw[0] = 0;
        assert!(iml_build_label(&mut io::Cursor::new(raw), 0).unwrap_err().message.contains("IMD1 header"));
    }

    #[test]
    fn a_load_source_whose_build_label_does_not_read_is_read_without_one() {
        let mut ls = load_source(LABEL, &[]);
        let read = |ls: &Vec<u8>| read_lid_directory(&mut io::Cursor::new(ls.clone()), 0, &|blk| Ok(blk * IML_BLOCK), "test");
        assert_eq!(read(&ls).unwrap(), (Some(LABEL.to_string()), vec![]));
        // the banner offset's low byte moves the label past the end of the load source
        ls[11] = 0xff;
        assert_eq!(read(&ls).unwrap(), (None, vec![]));
    }

    #[test]
    fn a_disc_is_an_iso_with_the_load_source_in_its_root() {
        let plain: Vec<u8> = (0..1024u32).map(|i| (i % 251) as u8).collect();
        let text = b"compressed objects are decompressed as they are read".to_vec();
        let packed = lz::object(&[lz::literal_block(&text)], text.len());
        let ls = load_source(
            LABEL,
            &[("80900702", 0x9a00_1000, plain.clone(), false), ("80900701", 0x9102_0000, packed, true), ("c5d5c440", 0, vec![0; 512], false)],
        );
        // the load source under the name the reader looks for: the role table's
        let ls_name = format!("{}.;1", load_source_file());
        let path = write("disc.iso", &iso("I_BASE_01", &[("README.TXT;1", b"hello"), (&ls_name, &ls)]));

        assert_eq!(check_disc(&path).map(|v| v.format), Ok(disc::Format::Iso9660));
        assert_eq!(volume_id(&path), "I_BASE_01");
        let d = Directory::new(&path, None).unwrap();
        assert_eq!(d.build_label.as_deref(), Some(LABEL));
        assert_eq!(d.load_source.0, ls_name);
        assert_eq!(d.load_source.1, 20 * ISO_BLOCK, "after the root directory and the first file's block");
        assert_eq!(d.objects().iter().map(|o| o.obj_id.as_str()).collect::<Vec<_>>(), ["80900702", "80900701"]);
        let v = d.get("80900702").unwrap();
        assert_eq!((v.load_addr, v.byte_len, v.compressed), (0x9a00_1000, 1024, false));
        assert_eq!((v.date.as_str(), v.time.as_str()), ("2000-01-02", "12:34"));
        assert_eq!(*d.read(v).unwrap(), plain);
        let n = d.get("80900701").unwrap();
        assert!(n.compressed);
        assert_eq!(*d.read(n).unwrap(), text);
        assert_eq!(d.covering(0x9a00_1100).unwrap().obj_id, "80900702");
        assert_eq!(d.covering(0x9102_0000).unwrap().obj_id, "80900701");
        assert!(d.covering(0x9a00_1000 + 1024).is_none() && d.covering(0x10).is_none());
        assert!(d.get("80900799").unwrap_err().message.contains("no object 80900799"));
        assert_eq!(d.describe(), format!("the load source {ls_name} build {LABEL} on {} (2 objects)", path.display()));
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn what_is_not_an_install_disc_says_why() {
        let no_ls = write("nols.iso", &iso("DATA", &[("README.TXT;1", b"hello")]));
        let e = Directory::new(&no_ls, None).unwrap_err();
        let want = format!("no {} in the disc's root directory (1 entries)", load_source_file());
        assert!(e.message.contains(&want), "{e}");

        let not_iso = write("junk.iso", &vec![0u8; 20 * 2048]);
        assert_eq!(check_disc(&not_iso), Err("no ISO 9660 or UDF volume descriptor at block 16".to_string()));
        assert!(Directory::new(&not_iso, None).unwrap_err().message.contains("no ISO 9660 volume descriptor"));

        let mut odd = iso("ODD", &[]);
        odd.push(0);
        let odd = write("odd.iso", &odd);
        assert!(check_disc(&odd).unwrap_err().contains("is not a whole number of 2048-byte blocks"));

        let bad_ls = write("badls.iso", &iso("X", &[(load_source_file(), &vec![0x11u8; 2048])]));
        assert!(Directory::new(&bad_ls, None).unwrap_err().message.contains("does not open with the IML header (found 11111111)"));

        let mut cut = load_source(LABEL, &[("80900702", 0x1000, vec![1; 512], false)]);
        cut[1024 + 2..1024 + 4].copy_from_slice(&900u16.to_be_bytes());
        let cut = write("cut.iso", &iso("X", &[(load_source_file(), &cut)]));
        assert!(Directory::new(&cut, None).unwrap_err().message.contains("the LID directory is cut short"));
        for p in [no_ls, not_iso, odd, bad_ls, cut] {
            std::fs::remove_file(p).unwrap();
        }
    }

    #[test]
    fn a_declared_disc_resolves_to_a_medium_or_says_why_not() {
        let path = write("m.iso", &iso("VOLUME", &[]));
        let m = resolve(Some(&Named::given(path.to_str().unwrap())), Origin::Cdrom, None);
        assert_eq!(m.path.as_deref(), Some(path.as_path()));
        assert_eq!(m.describe(), format!("{}  volume VOLUME  (--cdrom)", path.display()));

        let empty = resolve(None, Origin::Cdrom, None);
        assert_eq!(empty.describe(), "NO DISC -- no disc was named -- (--cdrom): the optical drive is empty");
        assert!(empty.missing().starts_with("no install disc: no disc was named -- the optical drive is empty (--cdrom)."));

        let gone = resolve(Some(&Named::given("/nonexistent/x.iso")), Origin::MediaLoad, None);
        assert_eq!(gone.describe(), format!("NO DISC -- {} (media load): does not exist", on_host("/nonexistent/x.iso")));

        let udf = write("m.udf", &disc::udf_image(300, "UDFVOL01"));
        let m = resolve(Some(&Named::given(udf.to_str().unwrap())), Origin::MediaLoad, None);
        assert_eq!(m.describe(), format!("{}  volume UDFVOL01  (media load)", udf.display()));
        assert!(Directory::new(&udf, None).unwrap_err().message.contains("no ISO 9660 volume descriptor"), "no load source on a UDF disc");
        std::fs::remove_file(udf).unwrap();

        let junk = write("junk.bin", &[0u8; 4096]);
        assert!(resolve(Some(&Named::given(junk.to_str().unwrap())), Origin::Pack, None).why.contains("no ISO 9660 or UDF volume descriptor"));
        assert_eq!(compression_of(Path::new("/x/Disc.ISO.BZ2")), Some(".bz2"));
        assert_eq!(compression_of(Path::new("/x/disc.iso")), None);
        assert_eq!(absolute("/a/b/../c/./d").display().to_string(), on_host("/a/c/d"));
        std::fs::remove_file(path).unwrap();
        std::fs::remove_file(junk).unwrap();
    }

    /// A fresh temporary path that ends in `suffix` (what a disc's compression is read from).
    fn ending(tag: &str, suffix: &str) -> PathBuf {
        PathBuf::from(format!("{}{suffix}", temp_path(tag).display()))
    }

    /// `raw` compressed by the host's `tool` (bzip2 or gzip) into a file ending `suffix`.
    fn compressed(suffix: &str, tool: Tool, raw: &[u8]) -> PathBuf {
        use std::io::Write;
        let path = ending("disc", suffix);
        let mut child = tool
            .command()
            .arg("-c")
            .stdin(std::process::Stdio::piped())
            .stdout(std::fs::File::create(&path).unwrap())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(raw).unwrap();
        assert!(child.wait().unwrap().success());
        path
    }

    /// Whether a test that runs `tools` runs here: skipped only where the host is not expected
    /// to have one and lacks it; on a host expected to have them, a missing one fails the test.
    fn runs(tools: &[Tool]) -> bool {
        tools.iter().all(|t| t.expected() || t.found())
    }

    fn mtime(path: &Path) -> std::time::SystemTime {
        std::fs::metadata(path).unwrap().modified().unwrap()
    }

    #[test]
    fn a_compressed_disc_is_decompressed_once_into_the_cache() {
        if !runs(&[Tool::Bzip2, Tool::Gzip]) {
            return;
        }
        let raw = iso("TESTVOL", &[]);
        for (suffix, program) in [(".bz2", Tool::Bzip2), (".gz", Tool::Gzip)] {
            let src = compressed(&format!(".iso{suffix}"), program, &raw);
            let before = (std::fs::read(&src).unwrap(), mtime(&src));
            let cache = temp_path("cache").join("media");
            let m = resolve(Some(&Named::given(src.to_str().unwrap())), Origin::Pack, Some(&cache));
            assert_eq!(m.source, Some(Named::File(src.clone())), "{}", m.why);
            let sha = solstice_formats::sha256::hex(&solstice_formats::sha256::digest(&before.0));
            assert_eq!(m.path.as_deref(), Some(cache.join(format!("{sha}.iso")).as_path()));
            assert_eq!(std::fs::read(m.path.as_ref().unwrap()).unwrap(), raw);
            assert_eq!(m.volume.as_deref(), Some("TESTVOL"));
            assert!(m.describe().ends_with(&format!("  decompressed from {}", src.display())), "{}", m.describe());
            assert_eq!((std::fs::read(&src).unwrap(), mtime(&src)), before, "the user's file changed");
            assert!(m.note.as_deref().is_some_and(|n| n.contains("decompressed once")), "{:?}", m.note);
            assert_eq!(std::fs::read_dir(&cache).unwrap().count(), 1, "nothing but the copy is left in the cache");
            let again = resolve(Some(&Named::given(src.to_str().unwrap())), Origin::Pack, Some(&cache));
            assert_eq!(again.path, m.path);
            assert!(again.note.as_deref().is_some_and(|n| n.contains("already in the cache")), "{:?}", again.note);
            std::fs::remove_dir_all(cache.parent().unwrap()).unwrap();
            std::fs::remove_file(src).unwrap();
        }
    }

    #[test]
    fn a_compressed_udf_disc_is_cached_as_udf_whatever_its_name() {
        if !runs(&[Tool::Bzip2]) {
            return;
        }
        let raw = disc::udf_image(300, "UDFVOL01");
        for suffix in [".udf.bz2", ".iso.bz2"] {
            let src = compressed(suffix, Tool::Bzip2, &raw);
            let cache = temp_path("cache").join("media");
            let m = resolve(Some(&Named::given(src.to_str().unwrap())), Origin::Pack, Some(&cache));
            let sha = solstice_formats::sha256::hex(&solstice_formats::sha256::digest(&std::fs::read(&src).unwrap()));
            assert_eq!(m.path.as_deref(), Some(cache.join(format!("{sha}.udf")).as_path()), "{}", m.why);
            assert_eq!(m.volume.as_deref(), Some("UDFVOL01"));
            let again = resolve(Some(&Named::given(src.to_str().unwrap())), Origin::Pack, Some(&cache));
            assert_eq!(again.path, m.path);
            assert!(again.note.as_deref().is_some_and(|n| n.contains("already in the cache")), "{:?}", again.note);
            assert_eq!(std::fs::read_dir(&cache).unwrap().count(), 1, "nothing but the copy is left in the cache");
            std::fs::remove_dir_all(cache.parent().unwrap()).unwrap();
            std::fs::remove_file(src).unwrap();
        }
    }

    #[test]
    fn a_plain_disc_is_read_where_it_is_and_a_compressed_file_that_is_not_a_disc_is_refused() {
        if !runs(&[Tool::Bzip2, Tool::Gzip]) {
            return;
        }
        let plain = write("plain.iso", &iso("PLAIN", &[]));
        let cache = temp_path("cache");
        let m = resolve(Some(&Named::given(plain.to_str().unwrap())), Origin::Pack, Some(&cache));
        assert_eq!((m.path.as_deref(), m.source), (Some(plain.as_path()), Some(Named::File(plain.clone()))));
        assert!(m.note.is_none() && !cache.exists());
        let junk = compressed(".iso.gz", Tool::Gzip, &b"not a disc".repeat(1000));
        let m = resolve(Some(&Named::given(junk.to_str().unwrap())), Origin::Pack, Some(&cache));
        assert!(m.path.is_none() && m.why.contains("not an ISO 9660"), "{}", m.why);
        assert_eq!(std::fs::read_dir(&cache).unwrap().count(), 0, "nothing is left behind");
        let broken = ending("broken", ".iso.bz2");
        std::fs::write(&broken, b"BZh9 this is not bzip2 data").unwrap();
        let m = resolve(Some(&Named::given(broken.to_str().unwrap())), Origin::Pack, Some(&cache));
        assert!(m.path.is_none() && m.why.contains("does not decompress: bzip2 -dc"), "{}", m.why);
        assert_eq!(std::fs::read_dir(&cache).unwrap().count(), 0);
        let m = resolve(Some(&Named::given(junk.to_str().unwrap())), Origin::Pack, None);
        assert!(m.why.contains("is compressed and there is no media cache to decompress it into"), "{}", m.why);
        for p in [plain, junk, broken] {
            std::fs::remove_file(p).unwrap();
        }
        std::fs::remove_dir_all(cache).unwrap();
    }

    #[test]
    fn a_tapes_directory_counts_records_and_an_object_spans_records() {
        // the load source cut into records: two header blocks, the directory, then one object
        // in two records of unequal size and another in one
        let a: Vec<u8> = [vec![1u8; 512], vec![2u8; 1024]].concat();
        let b: Vec<u8> = (0..512u32).map(|i| i as u8).collect();
        let ls = load_source(LABEL, &[("80900702", 0x9a00_1000, a.clone(), false), ("80900701", 0x9102_0000, b.clone(), false)]);
        // on a tape an entry's block offset is a record number: 3 for the first object, 5 for
        // the second (the first takes records 3 and 4)
        let mut ls = ls;
        ls[1024 + 0x20 + 4..1024 + 0x20 + 8].copy_from_slice(&3u32.to_be_bytes());
        ls[1024 + 0x40 + 4..1024 + 0x40 + 8].copy_from_slice(&5u32.to_be_bytes());
        let records = vec![
            ls[..512].to_vec(),
            ls[512..1024].to_vec(),
            ls[1024..1536].to_vec(),
            a[..512].to_vec(),
            a[512..].to_vec(),
            b.clone(),
        ];
        let path = write("savsys.tap", &tape("SAVSYS", "QFILEIML", &records));

        let d = TapeDirectory::new(&path, None).unwrap();
        assert_eq!(d.build_label.as_deref(), Some(LABEL));
        assert_eq!((d.volume.as_str(), d.load_source.0.as_str()), ("SAVSYS", "QFILEIML"));
        assert_eq!(d.objects().iter().map(|o| o.obj_id.as_str()).collect::<Vec<_>>(), ["80900702", "80900701"]);
        let v = d.get("80900702").unwrap();
        assert_eq!((v.load_addr, v.byte_len), (0x9a00_1000, 0x600));
        assert_eq!(*d.read(v).unwrap(), a);
        assert_eq!(*d.read(d.get("80900701").unwrap()).unwrap(), b);
        assert_eq!(d.covering(0x9a00_1100).unwrap().obj_id, "80900702");
        assert!(d.describe().contains("on tape volume SAVSYS") && d.describe().contains("(2 objects in 6 records)"));
        assert_eq!((d.medium_name(), d.segment("80900702")), ("SAVSYS tape", Some(0x9a)));
        assert_eq!(tape_file_records(&path, 0).unwrap().len(), 6);
        assert!(tape_file_records(&path, 1).unwrap().is_empty(), "the marks that end the tape bound an empty file");
        assert!(tape_file_records(&path, 2).unwrap_err().message.contains("the tape ends before file 3 does"));
        std::fs::remove_file(path).unwrap();
    }

    /// The directory test's volume in AWSTAPE form reads the same: the name selects the
    /// container, and a record in more than one chunk, or a SIMH image under an `.aws` name,
    /// is refused.
    #[test]
    fn an_awstape_save_tape_reads_the_same_as_a_simh_one() {
        use solstice_formats::tape::{Header, END, NEW};
        let a: Vec<u8> = [vec![1u8; 512], vec![2u8; 1024]].concat();
        let b: Vec<u8> = (0..512u32).map(|i| i as u8).collect();
        let mut ls = load_source(LABEL, &[("80900702", 0x9a00_1000, a.clone(), false), ("80900701", 0x9102_0000, b.clone(), false)]);
        ls[1024 + 0x20 + 4..1024 + 0x20 + 8].copy_from_slice(&3u32.to_be_bytes());
        ls[1024 + 0x40 + 4..1024 + 0x40 + 8].copy_from_slice(&5u32.to_be_bytes());
        let records = vec![ls[..512].to_vec(), ls[512..1024].to_vec(), ls[1024..1536].to_vec(), a[..512].to_vec(), a[512..].to_vec(), b.clone()];
        let aws = |tag: &str, bytes: &[u8]| {
            let path = PathBuf::from(format!("{}.aws", temp_path(tag).display()));
            std::fs::write(&path, bytes).unwrap();
            path
        };
        let path = aws("savsys", &aws_tape("SAVSYS", "QFILEIML", &records));
        assert_eq!(tape_volume_labels(&path).unwrap(), ("SAVSYS".to_string(), "QFILEIML".to_string()));
        let d = TapeDirectory::new(&path, None).unwrap();
        assert_eq!((d.volume.as_str(), d.load_source.0.as_str(), d.build_label.as_deref()), ("SAVSYS", "QFILEIML", Some(LABEL)));
        assert_eq!(d.objects().iter().map(|o| o.obj_id.as_str()).collect::<Vec<_>>(), ["80900702", "80900701"]);
        assert_eq!(*d.read(d.get("80900702").unwrap()).unwrap(), a);
        assert_eq!(*d.read(d.get("80900701").unwrap()).unwrap(), b);
        assert_eq!(tape_file_records(&path, 0).unwrap().len(), 6);
        assert!(tape_file_records(&path, 1).unwrap().is_empty());
        assert!(tape_file_records(&path, 2).unwrap_err().message.contains("the tape ends before file 3 does"));
        // the same bytes under a `.tap` name are not a SIMH image
        let as_tap = write("aws-as-tap.tap", &aws_tape("SAVSYS", "QFILEIML", &records));
        assert!(tape_file_records(&as_tap, 0).is_err() || tape_volume_labels(&as_tap).unwrap().0.is_empty());
        // a SIMH image under an `.aws` name is refused by its flags
        let simh = aws("simh-as-aws", &tape("SAVSYS", "QFILEIML", &records));
        assert!(tape_file_records(&simh, 0).unwrap_err().message.contains("undecoded chunk flags E5D6"));
        assert_eq!(tape_volume_labels(&simh).unwrap(), (String::new(), String::new()));
        // a record in two chunks is refused naming its offset
        let mut long = aws_tape("SAVSYS", "QFILEIML", &[]);
        long.truncate(long.len() - 18); // drop the three closing marks: the file's opening mark is in place
        let at = long.len();
        long.extend_from_slice(&Header::encode(4, 0, NEW));
        long.extend_from_slice(&[1, 2, 3, 4]);
        long.extend_from_slice(&Header::encode(1, 4, END));
        long.push(5);
        let long = aws("two-chunks", &long);
        let e = tape_file_records(&long, 0).unwrap_err();
        assert!(e.message.contains("is in 2 chunks (5 bytes)") && e.message.contains(&format!("at offset {at:#x}")), "{e}");
        for p in [path, as_tap, simh, long] {
            std::fs::remove_file(p).unwrap();
        }
    }

    /// Records of odd length, with SIMH's pad byte or without it: the same records, and the
    /// same as the tape unit reads.
    #[test]
    fn odd_length_records_read_in_either_framing_as_the_tape_unit_reads_them() {
        use solstice_devices::{Tape6382, TapeRead, TapeUnit};
        let records = vec![vec![1u8; 643], vec![2; 512], vec![3; 311]];
        let padded = tape("SAVSYS", "QFILEIML", &records);
        let mut unpadded = tape("SAVSYS", "QFILEIML", &[]);
        unpadded.truncate(unpadded.len() - 12); // drop the closing marks
        for r in &records {
            let n = (r.len() as u32).to_le_bytes();
            unpadded.extend([&n[..], r, &n].concat());
        }
        unpadded.extend([0; 12]);
        assert_eq!(padded.len(), unpadded.len() + 2);
        for (tag, image) in [("odd-padded.tap", padded), ("odd-unpadded.tap", unpadded)] {
            let path = write(tag, &image);
            let got: Vec<Vec<u8>> = tape_file_records(&path, 0).unwrap().iter().map(|&(off, n)| image[off as usize..(off + n) as usize].to_vec()).collect();
            assert_eq!(got, records, "{tag}");
            let mut drive = Tape6382::with_media(&path).unwrap();
            drive.space(1, true).unwrap();
            for r in &records {
                assert_eq!(drive.read_forward(1024).unwrap(), TapeRead::Block { data: r.clone(), overlength: None }, "{tag}");
            }
            std::fs::remove_file(path).unwrap();
        }
        // a record its trailer does not close is refused, as the unit refuses it
        let mut torn = tape("SAVSYS", "QFILEIML", &records);
        let at = 3 * 88 + 4 + 4 + 643 + 1;
        torn[at] ^= 1;
        let path = write("torn.tap", &torn);
        assert!(tape_file_records(&path, 0).unwrap_err().message.contains("has header length 643 but trailer"));
        assert!(Tape6382::with_media(&path).unwrap_err().to_string().contains("has header length 643 but trailer"));
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn a_tape_that_is_not_one_is_refused() {
        let path = write("short.tap", &[0x10, 0, 0, 0, 1, 2, 3]);
        assert!(tape_file_records(&path, 0).unwrap_err().message.contains("runs past the end of the file"));
        assert_eq!(tape_volume_labels(&path).unwrap(), (String::new(), String::new()));
        let unlabeled = write("nolabel.tap", &[&[0u8; 4][..], &record(&[0x11; 512]), &[0u8; 8][..]].concat());
        let e = TapeDirectory::new(&unlabeled, None).unwrap_err();
        assert!(e.message.contains("file 1 (unlabeled) does not open with the IML header"), "{e}");
        std::fs::remove_file(path).unwrap();
        std::fs::remove_file(unlabeled).unwrap();
    }

    /// A one-request HTTP server on the loopback: answers `status` with `body` to the first
    /// request and is gone.  Returns the URL it listens at.
    fn serve_once(status: &'static str, body: Vec<u8>) -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            use std::io::Write;
            let (mut s, _) = listener.accept().unwrap();
            let mut request = [0u8; 4096];
            let _ = s.read(&mut request);
            let head = format!("HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
            s.write_all(head.as_bytes()).unwrap();
            s.write_all(&body).unwrap();
        });
        format!("http://127.0.0.1:{port}")
    }

    #[test]
    fn a_url_is_recognised_and_not_made_into_a_path() {
        for url in ["http://a/b.iso", "HTTPS://A/B.ISO", "https://media.example/x/I_BASE_01.iso.bz2?k=v"] {
            assert!(is_url(url), "{url}");
            assert_eq!(absolute(url), PathBuf::from(url));
        }
        for not in ["", "~/x.iso", "/a/http://b", "ftp://a/b.iso", "http:/a", "disc.iso"] {
            assert!(!is_url(not), "{not}");
        }
        assert_eq!(url_file_name("https://h/d/NET%2001.iso.bz2?x=1#f"), "NET 01.iso.bz2");
        assert_eq!(url_file_name("https://h/d/"), "medium");
        assert_eq!(url_file_name("https://h"), "h");
        assert_eq!(percent_decoded("a%2x%"), "a%2x%");
        assert_eq!(Named::given("/a/b.iso").via(&on_host("/a/b.iso")), "");
        assert_eq!(Named::given("/a/b.iso.bz2").via(&on_host("/c/x.iso")), format!("  decompressed from {}", on_host("/a/b.iso.bz2")));
        assert_eq!(Named::given("https://h/b.iso").via("/c/x.iso"), "  fetched from https://h/b.iso");
        assert_eq!(Named::given("  https://h/b.iso\n").to_string(), "  https://h/b.iso\n", "a URL prints as it was given");
        assert_eq!(Named::given("/a/./b/../c.iso"), Named::File(PathBuf::from(on_host("/a/c.iso"))));
    }

    #[test]
    fn a_disc_named_by_url_is_fetched_once_into_the_cache_read_only() {
        let raw = iso("NETVOL", &[]);
        let url = format!("{}/discs/NET_01.iso?x=1", serve_once("200 OK", raw.clone()));
        let cache = temp_path("cache").join("media");
        let m = resolve(Some(&Named::given(&url)), Origin::Pack, Some(&cache));
        assert_eq!(m.source, Some(Named::Url(url.clone())), "{}", m.why);
        let sha = solstice_formats::sha256::hex(&solstice_formats::sha256::digest(url.as_bytes()));
        assert_eq!(m.path.as_deref(), Some(cache.join(format!("{sha}-NET_01.iso")).as_path()));
        assert_eq!(std::fs::read(m.path.as_ref().unwrap()).unwrap(), raw);
        assert_eq!(m.volume.as_deref(), Some("NETVOL"));
        assert_eq!(m.wanted, url);
        assert!(m.describe().ends_with(&format!("  fetched from {url}")), "{}", m.describe());
        assert!(m.note.as_deref().is_some_and(|n| n.contains("fetched once") && n.contains("read-only")), "{:?}", m.note);
        assert!(std::fs::metadata(m.path.as_ref().unwrap()).unwrap().permissions().readonly());
        assert_eq!(std::fs::read_dir(&cache).unwrap().count(), 1, "nothing but the copy is left in the cache");
        // the server is gone: the second resolve is answered from the cache
        let again = resolve(Some(&Named::given(&url)), Origin::Pack, Some(&cache));
        assert_eq!(again.path, m.path);
        assert!(again.note.as_deref().is_some_and(|n| n.contains("already in the cache")), "{:?}", again.note);
        std::fs::remove_dir_all(cache.parent().unwrap()).unwrap();
    }

    #[test]
    fn a_compressed_disc_named_by_url_is_fetched_then_decompressed() {
        if !runs(&[Tool::Bzip2, Tool::Curl]) {
            return;
        }
        let raw = iso("NETBZ2", &[]);
        let packed = compressed(".iso.bz2", Tool::Bzip2, &raw);
        let bytes = std::fs::read(&packed).unwrap();
        std::fs::remove_file(packed).unwrap();
        let url = format!("{}/I_BASE_01.iso.bz2", serve_once("200 OK", bytes.clone()));
        let cache = temp_path("cache").join("media");
        let m = resolve(Some(&Named::given(&url)), Origin::Pack, Some(&cache));
        let sha = solstice_formats::sha256::hex(&solstice_formats::sha256::digest(&bytes));
        assert_eq!(m.path.as_deref(), Some(cache.join(format!("{sha}.iso")).as_path()), "{}", m.why);
        assert_eq!(std::fs::read(m.path.as_ref().unwrap()).unwrap(), raw);
        assert_eq!(m.source, Some(Named::Url(url.clone())));
        assert!(m.note.as_deref().is_some_and(|n| n.contains("fetched once") && n.contains("decompressed once")), "{:?}", m.note);
        assert_eq!(std::fs::read_dir(&cache).unwrap().count(), 2, "the fetched file and its decompressed copy");
        std::fs::remove_dir_all(cache.parent().unwrap()).unwrap();
    }

    #[test]
    fn a_url_that_does_not_fetch_is_refused_and_leaves_nothing_behind() {
        let url = format!("{}/missing.iso", serve_once("404 Not Found", b"gone".to_vec()));
        let cache = temp_path("cache").join("media");
        let m = resolve(Some(&Named::given(&url)), Origin::Pack, Some(&cache));
        assert!(m.path.is_none() && m.why.contains("does not fetch: curl") && m.why.contains("404"), "{}", m.why);
        assert_eq!(m.wanted, url);
        assert_eq!(std::fs::read_dir(&cache).unwrap().count(), 0, "nothing is left behind");
        let m = resolve(Some(&Named::given("https://127.0.0.1:1/x.iso")), Origin::Pack, None);
        assert!(m.why.contains("is fetched into the media cache, and there is none"), "{}", m.why);
        std::fs::remove_dir_all(cache.parent().unwrap()).unwrap();
    }

    #[test]
    fn a_cartridge_named_by_url_is_fetched_write_protected_and_a_path_is_made_absolute() {
        let url = format!("{}/saves/SAVSYS.tap", serve_once("200 OK", b"not really a tape".to_vec()));
        let cache = temp_path("cache").join("media");
        let (local, note) = cartridge(&Named::given(&url), Some(&cache)).unwrap();
        assert!(local.starts_with(&cache) && local.to_string_lossy().ends_with("-SAVSYS.tap"), "{}", local.display());
        assert!(std::fs::metadata(&local).unwrap().permissions().readonly(), "a cartridge from a URL is write-protected");
        assert!(note.as_deref().is_some_and(|n| n.contains("fetched once")), "{note:?}");
        let (again, note) = cartridge(&Named::given(&url), Some(&cache)).unwrap();
        assert_eq!(again, local);
        assert!(note.as_deref().is_some_and(|n| n.contains("already in the cache")), "{note:?}");
        assert_eq!(cartridge(&Named::given("/a/b/../c.tap"), None).unwrap(), (PathBuf::from(on_host("/a/c.tap")), None));
        std::fs::remove_dir_all(cache.parent().unwrap()).unwrap();
    }

    #[test]
    fn a_url_pasted_with_blank_space_is_taken_as_meant() {
        assert!(is_url("  https://h/x.iso\n") && is_url("\thttp://h/x.iso"));
        assert_eq!(cleaned_url(" https://h/V4R4 Demo/I_BASE_01.iso.bz2\n"), "https://h/V4R4%20Demo/I_BASE_01.iso.bz2");
        let raw = iso("SPACED", &[]);
        let base = serve_once("200 OK", raw.clone());
        let pasted = format!("{base}/V4R4 Demo/NET 01.iso\n");
        let cache = temp_path("cache").join("media");
        let m = resolve(Some(&Named::given(&pasted)), Origin::Pack, Some(&cache));
        assert_eq!(m.volume.as_deref(), Some("SPACED"), "{}", m.why);
        let sha = solstice_formats::sha256::hex(&solstice_formats::sha256::digest(cleaned_url(&pasted).as_bytes()));
        assert_eq!(m.path.as_deref(), Some(cache.join(format!("{sha}-NET 01.iso")).as_path()));
        assert_eq!(m.wanted, pasted, "the medium is named as the user named it");
        std::fs::remove_dir_all(cache.parent().unwrap()).unwrap();
    }

    #[test]
    fn a_url_that_serves_a_page_and_not_a_disc_is_refused_saying_so_and_the_copy_is_not_kept() {
        let page = b"<!DOCTYPE HTML PUBLIC \"-//W3C//DTD HTML 3.2 Final//EN\">\n<html><head><title>Index of /x</title></head><body>index</body></html>\n".to_vec();
        let url = format!("{}/x/", serve_once("200 OK", page.clone()));
        let cache = temp_path("cache").join("media");
        let m = resolve(Some(&Named::given(&url)), Origin::Pack, Some(&cache));
        assert!(m.path.is_none(), "{}", m.describe());
        assert!(m.why.contains("no ISO 9660 or UDF volume descriptor"), "{}", m.why);
        assert!(m.why.contains(&format!("the URL served {} bytes, an HTML page", page.len())) && m.why.ends_with("the fetched copy is not kept"), "{}", m.why);
        assert_eq!(std::fs::read_dir(&cache).unwrap().count(), 0, "the page is not kept in the cache");
        std::fs::remove_dir_all(cache.parent().unwrap()).unwrap();
    }
}
