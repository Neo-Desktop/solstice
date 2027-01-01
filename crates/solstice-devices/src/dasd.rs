//! A disk unit and the host file behind it.
//!
//! [`DasdImage`] is the file: open-or-create, locked for its lifetime, read and
//! written at `sector * sector_size` of the unit's bytes.  The file is either
//! **qcow2** ([`crate::qcow2`]: what a new image is made as, [`DEFAULT_FORMAT`]) or
//! **raw** (the bytes in order, sparse); which one is read from its first bytes,
//! never from its name.  In both, the unit's bytes are the same stream -- each
//! 520-byte sector at `sector * 520` -- so `qemu-img convert` turns one into the
//! other.  A qcow2 image holds the snapshots of the disk ([`DasdImage::qcow2`]),
//! and a blank page in it costs the host nothing.  [`DasdUnit`] is the unit the
//! controller sees: 520-byte sectors that travel as two buffer lists, headers
//! (8 bytes each) then data (512 each) — a contiguous 520-byte layout would put
//! the Reallocation Control Page signature into the header buffer, and the
//! driver would read zeros and reformat.
//!
//! Turning a command block into one of these calls, and the answer into
//! DATA-IN segments, is the controller's job: there is no RRCB and no DMA here.
//!
//! **Locking.**  Two runs that write one file is a corruption an operator would debug as an
//! emulator bug, so a second run fails fast.  The lock is a **lock FILE** next to the image,
//! created `O_EXCL` and removed on drop: `create_new(true)` is atomic on every filesystem the
//! machine runs on, and the file names its holder, which a refusal quotes.  It is named from
//! the image's canonical path ([`lock_path_for`]), so a symbolic link to the image, or to its
//! directory, finds the same lock.  A drop removes the lock file only while it is still the one
//! the guard made: one removed by hand and made again by another run is that run's.
//!
//! A file has names a canonical path does not join -- a hard link, another mount of its
//! directory -- and each would have a lock file of its own.  So the image itself is held too
//! ([`LockGuard::hold_file`]): the host's advisory lock on an open of it
//! ([`solstice_host::fs::lock_exclusive`]: `flock` on Unix, a byte far past the end with
//! `LockFileEx` on Windows), and its identity in a list of the files this process holds.  A
//! second name for a held image is refused before anything is written through it.  On a file
//! system that takes no lock at all (an NFS mount without its lock service), only another
//! holder's lock refuses: the image is held by its lock file and the list, and its lock note
//! says that another name in another process is not refused there.
//!
//! What a lock file does NOT get, and the host's lock does, is automatic release when
//! the holder dies, and an object owned by an embedding interpreter may never
//! be dropped.  Two things cover it:
//!
//! * **Stale detection.**  The lock NAMES its pid, and the pid is READ.  If
//!   that process is gone the lock is stale and this open takes it over, saying
//!   so in one line ([`DasdImage::lock_note`]); if the process is alive the open
//!   is refused.  Liveness is the host's answer
//!   ([`solstice_host::process::process_alive`]: `kill(pid, 0)` on Unix,
//!   `OpenProcess` on Windows), and a process another user runs counts as alive.
//!   Two runs that judge the same lock stale do not both take it: the takeover
//!   is under a lock of its own (`PATH.lock.takeover`), whose holder judges the
//!   lock again before it removes it.  A takeover lock a run that died
//!   mid-takeover left is judged as a lock is, and taken over the same way.
//! * **Explicit release** on every stop path, which is the machine's half: the
//!   machine detaches the bus, the storage controller drops its units, and
//!   dropping a [`DasdImage`] runs the guard here.
//!
//! No `std::os::unix` anywhere in this module: it is plain `std::fs`, and the
//! host's process and file calls.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use solstice_host::fs::{FileId, LockAttempt};

use crate::traits::{DiskGeometry, DiskUnit, Sectors, StorageUnit, UnitKind};

/// 8 header bytes then 512 of data (the header carries the tags).
pub const HEADER_BYTES: usize = 8;
pub const DATA_BYTES: usize = 512;
pub const SECTOR_SIZE: usize = HEADER_BYTES + DATA_BYTES;

/// The format a DASD image's file is in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    /// The unit's bytes in order, a sparse file of the unit's size.
    Raw,
    /// QEMU's copy-on-write format, version 3, uncompressed ([`crate::qcow2`]).
    Qcow2,
}

impl Format {
    pub fn name(self) -> &'static str {
        match self {
            Format::Raw => "raw",
            Format::Qcow2 => "qcow2",
        }
    }

    /// The format of the file at `path`, read from its first bytes.
    pub fn of(path: &Path) -> io::Result<Format> {
        Ok(if crate::qcow2::probe(path)? { Format::Qcow2 } else { Format::Raw })
    }
}

/// The format a new DASD image is made in.
pub const DEFAULT_FORMAT: Format = Format::Qcow2;

/// Why a qcow2 DASD image marked dirty is not opened to write, and what the operator can do:
/// the image's own repair, qemu-img's, or a snapshot resumed in its place.
pub fn dirty_refusal(path: &Path) -> String {
    format!("this qcow2 image was left mid-update (marked dirty: a run stopped while it wrote the image's tables, or a change to them failed part way), so its refcounts may count clusters nothing uses, or count some short; it is not opened to write until it is whole. {}", dirty_choices(path))
}

/// Why a qcow2 DASD image whose refcounts do not cover its tables is not opened to write,
/// though it is not marked dirty ([`crate::qcow2::Qcow2::counted_short`]), and the choices.
pub fn short_refusal(path: &Path, short: &crate::qcow2::Short) -> String {
    format!(
        "this qcow2 image is not marked dirty, but its refcounts do not cover its tables ({}), as a host crash or a power loss leaves an image whose last writes did not all reach the disk; written as it is, a cluster in use could be given out again, so it is not opened to write until it is whole. {}",
        short.line(),
        dirty_choices(path)
    )
}

/// The choices a dirty qcow2 DASD image leaves, in one sentence.
pub fn dirty_choices(path: &Path) -> String {
    let p = path.display();
    format!(
        "Choose one: `solstice dasd repair {p}` rebuilds its refcounts from its tables (`--dry-run` says what it would change); `qemu-img check -r all {p}` does the same; or resume a snapshot instead, `solstice init DIR --from PACKAGE`"
    )
}

/// The file behind a DASD image, in its format.
#[derive(Debug)]
pub enum Store {
    Raw(File),
    Qcow2(Box<crate::qcow2::Qcow2>),
}

impl Store {
    /// A new file at `path` (which must not exist) of `size` bytes, all zeros.
    pub fn create(path: &Path, size: u64, format: Format) -> io::Result<Store> {
        Ok(match format {
            Format::Raw => {
                let f = OpenOptions::new().read(true).write(true).create_new(true).open(path)?;
                let _ = solstice_host::fs::make_sparse(&f); // a file system without holes keeps it whole
                f.set_len(size)?; // sparse: holes read as zero
                Store::Raw(f)
            }
            Format::Qcow2 => Store::Qcow2(Box::new(crate::qcow2::Qcow2::create(path, size, solstice_formats::qcow2::CLUSTER_BITS, None)?)),
        })
    }

    /// The file at `path` in the format its first bytes say, to read (and to write when
    /// `writable`).  A qcow2 image over a backing file is refused: what lies below a DASD image
    /// is zeros, so the backing file's bytes would read as blank and a write would copy zeros up
    /// over them.  The file is opened once, and a qcow2 image's every refusal is made before the
    /// handle lets a write through, so an image refused is never written (a writable open clears
    /// what it does not keep).
    pub fn open(path: &Path, writable: bool) -> io::Result<Store> {
        let file = OpenOptions::new().read(true).write(writable).open(path)?;
        if !crate::qcow2::probe_file(&file)? {
            return Ok(Store::Raw(file));
        }
        let mut q = crate::qcow2::Qcow2::open_file(path, file, writable)?;
        if let Some(backing) = q.backing() {
            return Err(io::Error::new(
                ErrorKind::Unsupported,
                format!(
                    "{}: this qcow2 image is over the backing file {backing}, and a DASD image cannot have one: `qemu-img convert -O qcow2` writes it as one standalone image",
                    path.display()
                ),
            ));
        }
        if writable && q.is_dirty() {
            return Err(io::Error::new(ErrorKind::InvalidData, format!("{}: {}", path.display(), dirty_refusal(path))));
        }
        if writable {
            if let Some(short) = q.counted_short()? {
                return Err(io::Error::new(ErrorKind::InvalidData, format!("{}: {}", path.display(), short_refusal(path, &short))));
            }
            q.open_to_write()?;
        }
        Ok(Store::Qcow2(Box::new(q)))
    }

    /// The file at `path` to read only: nothing about it is changed, whatever it holds.
    pub fn open_read_only(path: &Path) -> io::Result<Store> {
        Store::open(path, false)
    }

    /// Whether the file is a qcow2 image marked dirty ([`dirty_refusal`]).
    pub fn is_dirty(&self) -> bool {
        matches!(self, Store::Qcow2(q) if q.is_dirty())
    }

    pub fn format(&self) -> Format {
        match self {
            Store::Raw(_) => Format::Raw,
            Store::Qcow2(_) => Format::Qcow2,
        }
    }

    /// The unit's bytes the file holds: a raw file's length, a qcow2 image's guest size.
    pub fn size(&self) -> io::Result<u64> {
        match self {
            Store::Raw(f) => Ok(f.metadata()?.len()),
            Store::Qcow2(q) => Ok(q.size()),
        }
    }

    /// Fill `buf` from `off`, ZERO-PADDING a short read -- a read past the end of the image is
    /// not an error, it is holes.
    pub fn read_at(&mut self, off: u64, buf: &mut [u8]) -> io::Result<()> {
        match self {
            Store::Raw(f) => {
                f.seek(SeekFrom::Start(off))?;
                let mut got = 0;
                while got < buf.len() {
                    match f.read(&mut buf[got..]) {
                        Ok(0) => break,
                        Ok(n) => got += n,
                        Err(ref e) if e.kind() == ErrorKind::Interrupted => continue,
                        Err(e) => return Err(e),
                    }
                }
                buf[got..].fill(0);
                Ok(())
            }
            Store::Qcow2(q) => q.read(off, buf, &mut crate::qcow2::zeros),
        }
    }

    /// Write `data` at `off`.
    pub fn write_at(&mut self, off: u64, data: &[u8]) -> io::Result<()> {
        store_write(self, off, data)
    }

    /// The (start, end) byte ranges of the unit that may hold other than zeros, in order: a
    /// raw file's data extents, a qcow2 image's stored clusters.
    pub fn data_extents(&mut self) -> io::Result<Vec<(u64, u64)>> {
        match self {
            Store::Raw(f) => {
                let size = f.metadata()?.len();
                Ok(solstice_host::fs::data_extents(f, size))
            }
            Store::Qcow2(q) => q.held_ranges(None, true),
        }
    }
}

/// A 6607-050: `0x7D0000 x 520` = 4.26 GB of holes.
pub const DEFAULT_SECTORS: u64 = 0x7D_0000;

/// Sector `0x50` = page 10, the first page the disk-unit driver reads: its
/// check for a sector reallocation in progress.
pub const RCP_SECTOR: u64 = 0x50;

/// `u16` at page+0x30; the driver writes 1 when it formats the page.
pub const RCP_IDLE_STATE: u16 = 1;

/// The EBCDIC string `"Reallocation Control Page"` blank-padded to 32 bytes.
/// A zero page does NOT read as "no reallocation in progress" — it reads as
/// UNFORMATTED, and the driver formats it with a `0x2083` Write-Verify.
pub const RCP_SIGNATURE: [u8; 32] = [
    0xd9, 0x85, 0x81, 0x93, 0x93, 0x96, 0x83, 0x81, 0xa3, 0x89, 0x96, 0x95, 0x40, 0xc3, 0x96, 0x95,
    0xa3, 0x99, 0x96, 0x93, 0x40, 0xd7, 0x81, 0x87, 0x85, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40,
];

/// The consumed prefix of an idle Reallocation Control Page: signature at +0,
/// `+0x20..+0x2f` zero (+0x24 is copied into the driver's context, +0x28/+0x2c
/// are the in-progress bookkeeping), the idle state at +0x30.  Exactly what the
/// driver itself writes when it formats the page.
pub fn rcp_page() -> [u8; 0x32] {
    let mut page = [0u8; 0x32];
    page[0..0x20].copy_from_slice(&RCP_SIGNATURE);
    page[0x30..0x32].copy_from_slice(&RCP_IDLE_STATE.to_be_bytes());
    page
}

/// The default 6607 geometry.
pub fn default_geometry() -> DiskGeometry {
    DiskGeometry { sectors: DEFAULT_SECTORS, sector_size: SECTOR_SIZE, header_bytes: HEADER_BYTES }
}

// ---------------------------------------------------------------- the lock

/// The lock file's existence IS the lock; dropping it releases.  With it, once the file it
/// locks is open, the host's own lock on that file ([`LockGuard::hold_file`]).
#[derive(Debug)]
pub(crate) struct LockGuard {
    path: PathBuf,
    /// The lock file's identity, as it was made: the drop removes what is at `path` only while
    /// it is still this file.  `None` where the host does not say; then a lock naming this
    /// process is taken as this one.
    id: Option<FileId>,
    /// The lock file, kept open for the guard's life: while it is open its identity is not
    /// given to another file, even once it is removed (a file system that reuses inode numbers
    /// would otherwise give a lock file made again in its place the same one).
    _file: File,
    /// What the lock is of, and what to do about a refusal, as [`take_lock_file`] was given them.
    what: String,
    advice: String,
    /// The locked file itself, held: see [`LockGuard::hold_file`].
    held: Option<HeldFile>,
}

impl Drop for LockGuard {
    fn drop(&mut self) {
        // the host's lock first: a run that finds the lock file gone finds the file free too
        drop(self.held.take());
        let ours = match self.id {
            Some(id) => File::open(&self.path).ok().and_then(|f| solstice_host::fs::identity(&f)) == Some(id),
            None => lock_pid(&self.path) == Some(std::process::id()),
        };
        if ours {
            let _ = fs::remove_file(&self.path);
        }
    }
}

/// A file whose host lock this process holds through a [`LockGuard`]: an open of it, locked.
#[derive(Debug)]
struct HeldFile {
    file: File,
    /// `None` where the host gives no identity: then only the host's lock tells another name.
    id: Option<FileId>,
    /// Whether this open holds the host's lock (not where the host's lock is the process's
    /// and the file could not be opened to write: see [`LockGuard::hold_file`]).
    locked: bool,
}

impl Drop for HeldFile {
    fn drop(&mut self) {
        if self.locked {
            solstice_host::fs::unlock(&self.file);
        }
        if let Some(id) = self.id {
            let mut held = held_files();
            if let Some(i) = held.iter().position(|(h, _)| *h == id) {
                held.remove(i);
            }
        }
    }
}

/// The files this process holds through a [`LockGuard`], by identity, with the name each was
/// held by.  Asked before the host's lock: where the host's lock is the process's (AIX), it
/// would let a second open in this process through.
static HELD_FILES: std::sync::Mutex<Vec<(FileId, PathBuf)>> = std::sync::Mutex::new(Vec::new());

fn held_files() -> std::sync::MutexGuard<'static, Vec<(FileId, PathBuf)>> {
    HELD_FILES.lock().unwrap_or_else(|e| e.into_inner())
}

/// The host's lock on `file` ([`solstice_host::fs::try_lock_exclusive`]); a test can make this
/// thread's answer a file system's that takes no lock.
fn host_lock(file: &File) -> LockAttempt {
    #[cfg(test)]
    if tests::NO_HOST_LOCK.with(|n| n.get()) {
        return LockAttempt::Unsupported(io::Error::new(ErrorKind::Unsupported, "no locks on this file system"));
    }
    solstice_host::fs::try_lock_exclusive(file)
}

/// Two lines for the session log, either of which may be missing, as one.
fn join_notes(a: Option<String>, b: Option<String>) -> Option<String> {
    match (a, b) {
        (Some(a), Some(b)) => Some(format!("{a}\n{b}")),
        (a, b) => a.or(b),
    }
}

impl LockGuard {
    /// Hold the file at `path` -- the one this lock is of, which must exist -- for as long as
    /// the lock is held: refused when this process holds the same file under another name, or
    /// another process holds the host's lock on it.
    ///
    /// The lock file is beside the file's name, and a file has more than one name: a hard link,
    /// or another mount of its directory.  (A symbolic link has one lock file: it is named from
    /// the canonical path.)  What every name shares is the file, so the file is locked too:
    /// the host's advisory lock ([`solstice_host::fs::lock_exclusive`]), on an open of the file
    /// kept for that alone, and the file's identity in this process's list of the files it
    /// holds.  Asked once the file is there and before it is written: a new file is held once
    /// it is made, an existing one before it is opened to write.  Held again when the name
    /// now names another file (an image removed and made anew), and the old one let go.
    ///
    /// Where the host's lock is the process's (AIX), closing any of the process's opens of the
    /// file releases it, and it cannot be taken on a file open for reading only; there the lock
    /// file and this process's list are what is left when the file cannot be opened to write.
    ///
    /// Where the file system takes no lock at all (an NFS mount without its lock service, a FUSE
    /// file system that refuses `flock`: [`LockAttempt::Unsupported`]), the file is held by the
    /// lock file and this process's list alone, as before the host's lock was asked, and the
    /// line returned says so for the session log: another name for the file in another process
    /// is not refused there.  Only another holder's lock refuses.
    pub(crate) fn hold_file(&mut self, path: &Path) -> io::Result<Option<String>> {
        let file = OpenOptions::new().read(true).write(true).open(path).or_else(|_| File::open(path))?;
        let id = solstice_host::fs::identity(&file);
        if let (Some(id), Some(held)) = (id, &self.held) {
            if held.id == Some(id) {
                return Ok(None); // already held
            }
        }
        let refuse = |why: String| {
            Err(io::Error::new(
                ErrorKind::WouldBlock,
                format!("{} {} is locked by another run ({why}); {}", self.what, path.display(), self.advice),
            ))
        };
        if let Some(id) = id {
            if let Some((_, by)) = held_files().iter().find(|(h, _)| *h == id) {
                return refuse(format!("it is the same file as {}, which this process holds", by.display()));
            }
        }
        let can_lock = solstice_host::fs::locks_exclude_within_process() || file.metadata().is_ok_and(|m| !m.permissions().readonly());
        let (locked, note) = if !can_lock {
            (false, None)
        } else {
            match host_lock(&file) {
                LockAttempt::Taken => (true, None),
                LockAttempt::Held => {
                    return refuse("another process holds the file itself, by another name: a hard link, another mount, or a lock file removed by hand".into());
                }
                LockAttempt::Unsupported(e) => (
                    false,
                    Some(format!(
                        "{} {}: its file system takes no lock on the file itself ({e}); held by its lock file and this process alone, so another run that opens it by another name (a hard link, another mount) is not refused",
                        self.what,
                        path.display()
                    )),
                ),
            }
        };
        if let Some(id) = id {
            held_files().push((id, path.to_path_buf()));
        }
        // the new hold first, then the old one let go: the old file's identity leaves the list
        self.held = Some(HeldFile { file, id, locked });
        Ok(note)
    }
}

/// The lock file of the file `image`: `NAME.lock` beside the file's canonical path, so that each
/// name a symbolic link gives the file has the one lock.  A file not there yet is named from
/// its directory's canonical path; a directory not there either, from `image` as it is.
pub fn lock_path_for(image: &Path) -> PathBuf {
    let canonical = fs::canonicalize(image).ok().or_else(|| {
        let name = image.file_name()?;
        let parent = image.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
        Some(fs::canonicalize(parent).ok()?.join(name))
    });
    let mut name = canonical.map_or_else(|| image.as_os_str().to_os_string(), |c| plain(c).into_os_string());
    name.push(".lock");
    PathBuf::from(name)
}

/// `path` without Windows' verbatim prefix (`\\?\C:\...` -> `C:\...`), which
/// `fs::canonicalize` gives there and nobody writes; a UNC or device path is left as it is.
fn plain(path: PathBuf) -> PathBuf {
    let text = path.to_string_lossy();
    match text.strip_prefix(r"\\?\") {
        Some(rest) if rest.as_bytes().get(1) == Some(&b':') => PathBuf::from(rest),
        _ => path,
    }
}

/// What `open_inner` writes into a new lock file, and what [`lock_pid`] reads
/// back out of an existing one.  One place, so the two can never drift.
fn lock_text(image: &Path) -> String {
    format!("solstice pid {} holds {}\n", std::process::id(), image.display())
}

/// The pid a lock file names, or `None` if it does not name one.
///
/// An unreadable or unparseable lock is `None` and so is never judged stale:
/// the conservative answer is "somebody holds this", because taking over a lock
/// we cannot explain is how two runs end up sharing a DASD image.
fn lock_pid(lock: &Path) -> Option<u32> {
    let text = fs::read_to_string(lock).ok()?;
    let mut words = text.split_whitespace();
    while let Some(w) = words.next() {
        if w == "pid" {
            return words.next().and_then(|p| p.parse::<u32>().ok());
        }
    }
    None
}

/// Is that process still running?
///
/// The host says: a process another user runs counts.  (A pid the host cannot
/// name -- above `i32::MAX` -- is judged running, and its lock stays the
/// operator's to remove.)
fn pid_alive(pid: u32) -> bool {
    i32::try_from(pid).map_or(true, solstice_host::process::process_alive)
}

/// A new lock file at `lock` (`create_new`: the one atomic step) naming this process as the
/// holder of `image`.  A lock whose pid could not be written (a full disk) is removed again: a
/// lock naming no pid is never judged stale, and would refuse every later run.
fn create_lock(lock: &Path, image: &Path) -> io::Result<LockGuard> {
    let f = OpenOptions::new().write(true).create_new(true).open(lock)?;
    let id = solstice_host::fs::identity(&f);
    let guard = LockGuard { path: lock.to_path_buf(), id, _file: f, what: String::new(), advice: String::new(), held: None };
    #[cfg(test)]
    if tests::FAIL_LOCK_WRITE.with(|f| f.replace(false)) {
        return Err(io::Error::new(ErrorKind::Other, "no space left on device (test)"));
    }
    write!(&guard._file, "{}", lock_text(image))?;
    Ok(guard)
}

/// The lock file of `path` (`PATH.lock`) acquired, a STALE one (its pid gone) taken over; `what`
/// names the file in a refusal and `advice` says what to do about one.  Returns the guard and,
/// when a lock was taken over, the one line that says so.
///
/// Two runs that find the same stale lock both judge it so; only one may take it over, or the
/// second would remove the lock the first just made.  The takeover is itself under a lock,
/// `PATH.lock.takeover` (created `create_new`, naming its holder): its holder reads the lock
/// again and removes it only if it still names the dead pid, and makes its own before it lets the
/// takeover go, so a run that waited for it reads a live holder.  A takeover lock is judged as
/// a lock is: one a run that died mid-takeover left (its pid gone) is taken over under a lock
/// of its own (`PATH.lock.takeover.takeover`), and so on, a few deep.
pub(crate) fn take_lock_file(path: &Path, what: &str, advice: &str) -> io::Result<(LockGuard, Option<String>)> {
    let lock = lock_path_for(path);
    match acquire(&lock, path, 0) {
        Ok((mut guard, taken)) => {
            (guard.what, guard.advice) = (what.to_string(), advice.to_string());
            let note = taken.first().map(|(_, pid)| {
                let mut line = format!(
                    "STALE LOCK taken over: {} named pid {pid}, which no longer exists \
                     (a run that died, or one whose Drop never ran); this run holds it now",
                    lock.display()
                );
                for (t, p) in &taken[1..] {
                    line.push_str(&format!("; the takeover lock {} named pid {p}, which no longer exists either", t.display()));
                }
                line
            });
            Ok((guard, note))
        }
        Err(NotTaken::Held(why)) => Err(io::Error::new(
            ErrorKind::WouldBlock,
            format!("{what} {} is locked by another run ({} exists, {why}); {advice}", path.display(), lock.display()),
        )),
        Err(NotTaken::Io(e)) => Err(e),
    }
}

/// Why a lock file was not taken.
enum NotTaken {
    /// Another run holds it (or it cannot be judged): why.
    Held(String),
    Io(io::Error),
}

/// How deep takeover locks are judged: a stale takeover lock is a run that died within the few
/// instructions a takeover takes; more than a few in a row is not litter to clear.
const TAKEOVER_DEPTH: usize = 3;

/// The lock file of a takeover of `lock`.
fn takeover_path(lock: &Path) -> PathBuf {
    let mut takeover = lock.as_os_str().to_os_string();
    takeover.push(".takeover");
    PathBuf::from(takeover)
}

/// The lock file `lock` (of `image`) acquired, a stale one taken over under its takeover lock
/// ([`takeover_path`], acquired the same way, `depth` deep).  Returns the guard and each stale
/// lock taken over (this one's first, then its takeovers'), with the pid it named.
fn acquire(lock: &Path, image: &Path, depth: usize) -> Result<(LockGuard, Vec<(PathBuf, u32)>), NotTaken> {
    match create_lock(lock, image) {
        Ok(guard) => return Ok((guard, Vec::new())),
        Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
        Err(e) => return Err(NotTaken::Io(e)),
    }
    // It exists.  WHO holds it decides whether this is exclusion or litter.
    let held = |why: String| Err(NotTaken::Held(why));
    let Some(pid) = lock_pid(lock) else {
        return held("and it names no pid, so it cannot be judged stale".into());
    };
    if pid_alive(pid) {
        let mine = if pid == std::process::id() { ", which is THIS process" } else { "" };
        return held(format!("held by pid {pid}, which is running{mine}"));
    }
    #[cfg(test)]
    if let Some(between) = tests::BEFORE_TAKEOVER.with(|h| h.borrow_mut().take()) {
        between();
    }
    // Stale: the holder is gone.  Take the takeover's lock, then judge the lock again.
    let takeover = takeover_path(lock);
    if depth >= TAKEOVER_DEPTH {
        return held(format!("pid {pid}'s stale lock cannot be taken over: {} and the takeover locks under it were all left by runs that are gone; remove them", takeover.display()));
    }
    let (_taking, mut taken) = match acquire(&takeover, image, depth + 1) {
        Ok(t) => t,
        Err(NotTaken::Held(why)) => return held(format!("pid {pid}'s stale lock is being taken over ({} exists, {why})", takeover.display())),
        Err(e) => return Err(e),
    };
    match lock_pid(lock) {
        Some(again) if again == pid && !pid_alive(pid) => fs::remove_file(lock).map_err(NotTaken::Io)?,
        // taken over (or released and taken) since it was read
        Some(again) if again != pid => return held(format!("re-taken by pid {again} while pid {pid}'s stale lock was judged")),
        Some(_) => return held(format!("held by pid {pid}, which is running")),
        None if lock.exists() => return held("and it names no pid, so it cannot be judged stale".into()),
        None => {}
    }
    match create_lock(lock, image) {
        Ok(guard) => {
            taken.insert(0, (lock.to_path_buf(), pid));
            Ok((guard, taken))
        }
        Err(e) if e.kind() == ErrorKind::AlreadyExists => held(format!("re-taken by another run while pid {pid}'s stale lock was removed")),
        Err(e) => Err(NotTaken::Io(e)),
    }
}

// ------------------------------------------------------------- the DASD image

/// The host file behind one disk unit.
///
/// Created as a SPARSE file of exactly `sectors * sector_size` (`set_len`, so
/// the 4.26 GB unit costs nothing until it is written) with the Reallocation
/// Control Page at sector `0x50` when asked, so a new unit is formatted and
/// idle exactly as the zero unit is — the file IS the unit, and the read-path
/// RCP overlay applies only to an imageless one.
#[derive(Debug)]
pub struct DasdImage {
    path: PathBuf,
    store: Store,
    geometry: DiskGeometry,
    created: bool,
    /// Set when this open took over a STALE lock; the caller puts it in the trace.
    lock_note: Option<String>,
    /// Held for the life of the DASD image; dropping it removes the lock file.
    _lock: LockGuard,
    /// The next write bumps the image's generation ([`generation_path`]): set at the open and
    /// at every snapshot, so the generation names each stretch of writes a snapshot could have
    /// been taken between.
    bump_armed: bool,
    /// Set when this open finished an overlay's fold ([`crate::fold`]); the caller puts it in
    /// the trace.
    fold_note: Option<String>,
    /// Opened with [`DasdImage::open_read_only`]: every write is refused.
    read_only: bool,
}

/// The file beside a DASD image that counts its generations: a decimal number, bumped by the
/// first write after the image is opened and after each snapshot.  A snapshot records it; a
/// resume refuses an image whose generation has moved on.
pub fn generation_path(image: &Path) -> PathBuf {
    let mut s = image.as_os_str().to_os_string();
    s.push(".gen");
    PathBuf::from(s)
}

/// The image's generation (0 when it has never been written through this engine).
pub fn generation(image: &Path) -> u64 {
    fs::read_to_string(generation_path(image)).ok().and_then(|s| s.trim().parse().ok()).unwrap_or(0)
}

impl DasdImage {
    /// Open the image, creating it ([`DEFAULT_FORMAT`]) if it is not there.  `rcp`
    /// writes the Reallocation Control Page into a NEWLY created image only.
    pub fn open(path: &Path, geometry: DiskGeometry, rcp: bool) -> io::Result<DasdImage> {
        DasdImage::open_inner(path, geometry, rcp, false)
    }

    /// A cold disk: the existing image is removed first.
    ///
    /// The standing cold-run rule applies — a stale disk from an earlier
    /// declaration is an environment change.
    pub fn open_fresh(path: &Path, geometry: DiskGeometry, rcp: bool) -> io::Result<DasdImage> {
        DasdImage::open_inner(path, geometry, rcp, true)
    }

    /// The image opened to read only, which must exist: nothing about the file is changed (no
    /// growth to `geometry`, no fold finished, a write refused), and a qcow2 image marked dirty is
    /// read as it is.  An image with an overlay marker other than this process's run is refused:
    /// what it reads as is not settled until a writable open finishes the marker.
    pub fn open_read_only(path: &Path, geometry: DiskGeometry) -> io::Result<DasdImage> {
        let (mut guard, note) = DasdImage::take_lock(path)?;
        let note = join_notes(note, guard.hold_file(path)?);
        if let Some(marker) = crate::fold::read_marker(path)? {
            if !matches!(marker.phase, crate::fold::Phase::Run { .. } if marker.is_own_run()) {
                return Err(io::Error::new(
                    ErrorKind::WouldBlock,
                    format!("{}: its overlay marker is not settled; a writable open of the image settles it first", path.display()),
                ));
            }
        }
        let store = Store::open_read_only(path)?;
        Ok(DasdImage {
            path: path.to_path_buf(),
            store,
            geometry,
            created: false,
            lock_note: note,
            _lock: guard,
            bump_armed: true,
            fold_note: None,
            read_only: true,
        })
    }

    /// The qcow2 image at `path` made whole ([`crate::qcow2::Qcow2::repair`]), its lock held
    /// meanwhile so that no running machine has it; a `dry_run` says what would change.  With
    /// it, the line the caller must show when a STALE lock was taken over to do it
    /// ([`DasdImage::lock_note`]).  A raw image has nothing to repair and is refused.
    pub fn repair(path: &Path, dry_run: bool) -> io::Result<(crate::qcow2::Repair, Option<String>)> {
        if Format::of(path)? != Format::Qcow2 {
            return Err(io::Error::new(ErrorKind::Unsupported, format!("{}: a raw image keeps no refcounts: there is nothing to repair", path.display())));
        }
        let (mut guard, note) = DasdImage::take_lock(path)?;
        let note = join_notes(note, guard.hold_file(path)?);
        Ok((crate::qcow2::Qcow2::repair(path, dry_run)?, note))
    }

    /// The image opened without reading its overlay marker: a fold opens the other image of a
    /// new disk this way, while it holds the marked one.
    pub(crate) fn open_unsettled(path: &Path, geometry: DiskGeometry) -> io::Result<DasdImage> {
        let (guard, note) = DasdImage::take_lock(path)?;
        DasdImage::locked(path, geometry, false, false, guard, note)
    }

    /// Lock the image, settle its overlay marker ([`crate::fold`]), then open it.  A fold
    /// marker is finished before a `fresh` open removes the image: a new disk being written
    /// from this one is completed first.
    fn open_inner(path: &Path, geometry: DiskGeometry, rcp: bool, fresh: bool) -> io::Result<DasdImage> {
        let (guard, note) = DasdImage::take_lock(path)?;
        let Some(marker) = crate::fold::read_marker(path)? else {
            return DasdImage::locked(path, geometry, rcp, fresh, guard, note);
        };
        match &marker.phase {
            // this process's own overlay, attached again to the next IPL's unit
            crate::fold::Phase::Run { .. } if marker.is_own_run() => DasdImage::locked(path, geometry, rcp, fresh, guard, note),
            crate::fold::Phase::Run { pid } => Err(crate::fold::run_refusal(&marker, *pid)),
            crate::fold::Phase::Fold { .. } => {
                if let Some(e) = crate::fold::gone_refusal(&marker, path) {
                    return Err(e);
                }
                let mut img = DasdImage::locked(path, marker.geometry, false, false, guard, note)?;
                let line = crate::fold::finish(&marker, &mut img)?;
                if !fresh && img.geometry == geometry {
                    img.fold_note = Some(line);
                    return Ok(img);
                }
                let DasdImage { _lock, lock_note, .. } = img;
                let mut img = DasdImage::locked(path, geometry, rcp, fresh, _lock, lock_note)?;
                img.fold_note = Some(line);
                Ok(img)
            }
        }
    }

    /// Open the image whose lock is held.
    fn locked(path: &Path, geometry: DiskGeometry, rcp: bool, fresh: bool, mut guard: LockGuard, mut note: Option<String>) -> io::Result<DasdImage> {
        if fresh && path.exists() {
            fs::remove_file(path)?;
        }
        let size = geometry.sectors * geometry.sector_size as u64;
        let existed = path.exists();
        // an existing image is never truncated: reopening it must boot the disk the last run
        // left behind.  The file itself is held before it is opened to write (another name for
        // it may be another run's), a new one once it is made.
        let mut store = if existed {
            note = join_notes(note, guard.hold_file(path)?);
            Store::open(path, true)?
        } else {
            let store = Store::create(path, size, DEFAULT_FORMAT)?;
            note = join_notes(note, guard.hold_file(path)?);
            store
        };
        if !existed {
            if rcp {
                let at = RCP_SECTOR * geometry.sector_size as u64 + geometry.header_bytes as u64;
                store_write(&mut store, at, &rcp_page())?;
            }
        } else if store.size()? < size {
            // a smaller declaration grew: extend the holes
            match &mut store {
                Store::Raw(f) => {
                    let _ = solstice_host::fs::make_sparse(f);
                    f.set_len(size)?;
                }
                Store::Qcow2(q) => q.grow(size)?,
            }
        }
        Ok(DasdImage {
            path: path.to_path_buf(),
            store,
            geometry,
            created: !existed,
            lock_note: note,
            _lock: guard,
            bump_armed: true,
            fold_note: None,
            read_only: false,
        })
    }

    /// On: writes leave the generation alone (a fold sets it itself).  Off: the next write
    /// bumps it, as after an open.
    pub(crate) fn fold_writes(&mut self, on: bool) {
        self.bump_armed = !on;
    }

    /// Refused when the image was opened to read only.
    fn writable(&self) -> io::Result<()> {
        if self.read_only {
            return Err(io::Error::new(ErrorKind::PermissionDenied, format!("{}: opened to read only", self.path.display())));
        }
        Ok(())
    }

    /// The image made all holes, `bytes` long (a qcow2 image keeps its snapshots).
    pub(crate) fn empty(&mut self, bytes: u64) -> io::Result<()> {
        self.writable()?;
        match &mut self.store {
            Store::Raw(f) => {
                let _ = solstice_host::fs::make_sparse(f);
                f.set_len(0)?;
                f.set_len(bytes)
            }
            Store::Qcow2(q) => q.reset(bytes),
        }
    }

    /// The one line the trace needs when this open finished an overlay's fold: what was
    /// written where.  `None` on the ordinary path.
    pub fn fold_note(&self) -> Option<&str> {
        self.fold_note.as_deref()
    }

    /// A write is about to land: the first after the open or a snapshot bumps the generation.
    fn note_write(&mut self) -> io::Result<()> {
        self.writable()?;
        if self.bump_armed {
            self.bump_armed = false;
            let next = generation(&self.path) + 1;
            crate::cow::write_whole(&generation_path(&self.path), format!("{next}\n").as_bytes())?;
        }
        Ok(())
    }

    /// Everything written to the image on disk once this returns (a fold's last step before
    /// its marker goes).
    pub(crate) fn sync(&mut self) -> io::Result<()> {
        match &mut self.store {
            Store::Raw(f) => f.sync_data(),
            Store::Qcow2(q) => q.sync(),
        }
    }

    /// A snapshot was taken: the next write starts a new generation.
    pub fn snapshot_epoch(&mut self) {
        self.bump_armed = true;
    }

    /// Acquire the image's lock file, taking over a STALE one.
    ///
    /// Returns the guard and, when a lock was taken over, the one line the
    /// caller must put in the trace: a lock silently reused looks exactly like
    /// a lock that was never there.
    fn take_lock(path: &Path) -> io::Result<(LockGuard, Option<String>)> {
        take_lock_file(path, "DASD image", "give this run its own machine directory, or stop that run / remove that file")
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The line the trace needs about this image's LOCK, when there is one: that a
    /// stale lock was taken over and whose it was, and that the file system takes no
    /// lock on the file itself ([`LockGuard::hold_file`]); both, a line each.  `None`
    /// on the ordinary path, where the lock was simply free.
    pub fn lock_note(&self) -> Option<&str> {
        self.lock_note.as_deref()
    }

    pub fn geometry(&self) -> DiskGeometry {
        self.geometry
    }

    /// True when this open call is what created the image.
    pub fn was_created(&self) -> bool {
        self.created
    }

    /// The unit's bytes the image holds.
    pub fn len_bytes(&self) -> io::Result<u64> {
        self.store.size()
    }

    pub fn format(&self) -> Format {
        self.store.format()
    }

    /// The qcow2 image behind the unit, for its snapshot table; `None` for a raw image.
    pub fn qcow2(&mut self) -> Option<&mut crate::qcow2::Qcow2> {
        match &mut self.store {
            Store::Qcow2(q) => Some(&mut **q),
            Store::Raw(_) => None,
        }
    }

    /// Fill `buf` from `off`, ZERO-PADDING a short read — a read past the end
    /// of the image is not an error, it is holes.
    pub fn read_at(&mut self, off: u64, buf: &mut [u8]) -> io::Result<()> {
        self.store.read_at(off, buf)
    }

    /// Write `data` at `off`.  Zeros go through [`DasdImage::clear`], so a
    /// sector the system writes as zeros costs the host nothing where the image
    /// is still a hole.
    pub fn write_at(&mut self, off: u64, data: &[u8]) -> io::Result<()> {
        self.note_write()?;
        if solstice_host::simd::is_zero(data) {
            return self.clear(off, data.len() as u64);
        }
        store_write(&mut self.store, off, data)
        // `File` is unbuffered: there is no flush to issue here; durability past
        // a host crash is not claimed.
    }

    /// Make `len` bytes at `off` read as zero, writing only the blocks that do
    /// not already: a hole stays a hole.  Clearing the whole image empties the
    /// file and sets its length again, which leaves it all holes.  (`std` has no
    /// hole punch, so a cleared block of a raw image that held data is written as
    /// zeros; a qcow2 image releases a cluster a clear leaves blank.)
    pub fn clear(&mut self, off: u64, len: u64) -> io::Result<()> {
        self.note_write()?;
        let size = self.store.size()?;
        if let Store::Qcow2(q) = &mut self.store {
            if off == 0 && len >= size {
                return q.reset(size.max(len));
            }
            return q.write_zeroes(off, len, &mut crate::qcow2::zeros);
        }
        let Store::Raw(file) = &mut self.store else { unreachable!() };
        if off == 0 && len >= size {
            let _ = solstice_host::fs::make_sparse(file);
            file.set_len(0)?;
            return file.set_len(len);
        }
        const BLOCK: usize = 4096;
        const RUN: usize = 1 << 20;
        const ZEROS: [u8; BLOCK] = [0; BLOCK];
        let mut buf = vec![0u8; RUN.min(len as usize)];
        let (mut at, end) = (off, off + len);
        while at < end {
            let n = ((end - at) as usize).min(buf.len());
            self.store.read_at(at, &mut buf[..n])?;
            let Store::Raw(file) = &mut self.store else { unreachable!() };
            for (i, block) in buf[..n].chunks(BLOCK).enumerate() {
                if !solstice_host::simd::is_zero(block) {
                    file.seek(SeekFrom::Start(at + (i * BLOCK) as u64))?;
                    file.write_all(&ZEROS[..block.len()])?;
                }
            }
            at += n as u64;
        }
        Ok(())
    }

    /// Set `len` bytes at `off` to one byte; a zero fill is a [`DasdImage::clear`].
    pub fn fill(&mut self, off: u64, len: u64, byte: u8) -> io::Result<()> {
        self.note_write()?;
        if byte == 0 {
            return self.clear(off, len);
        }
        const RUN: usize = 1 << 20;
        let run = vec![byte; RUN.min(len.max(1) as usize)];
        let (mut at, end) = (off, off + len);
        while at < end {
            let n = (end - at).min(run.len() as u64) as usize;
            store_write(&mut self.store, at, &run[..n])?;
            at += n as u64;
        }
        Ok(())
    }
}

/// `data` written at `off` of the file, in its format.
fn store_write(store: &mut Store, off: u64, data: &[u8]) -> io::Result<()> {
    match store {
        Store::Raw(f) => {
            f.seek(SeekFrom::Start(off))?;
            f.write_all(data)
        }
        Store::Qcow2(q) => q.write(off, data, &mut crate::qcow2::zeros),
    }
}

// ---------------------------------------------------------------- the unit

/// A disk unit: a [`DasdImage`], or an in-memory unit when no file is given.  Every model
/// has the same sector; the models differ in their sector count and in the name the unit
/// describes itself by.
///
/// Read precedence: the image, else the Reallocation Control Page declaration
/// on an imageless unit, else zeros — and then the write store on top of
/// whichever it was.
#[derive(Debug)]
pub struct DasdUnit {
    /// "CCIN-model", for the controller's description of the unit.
    model: String,
    geometry: DiskGeometry,
    image: Option<DasdImage>,
    /// Off, the image is read-only and writes are held in memory (a
    /// pristine-copy replay).  Set by [`DasdUnit::with_write_through`] and TRUE
    /// for every built unit; only this crate's own tests take the off arm.
    write_through: bool,
    /// Whole 520-byte sectors the guest wrote, by sector number.
    store: BTreeMap<u64, Vec<u8>>,
    /// The zero unit carries an idle Reallocation Control Page.  Set by
    /// [`DasdUnit::with_rcp`] and TRUE for every built unit; only this crate's
    /// own tests take the off arm.
    rcp: bool,
    /// Where the last write or fill went, for the controller's trace line.
    sink: String,
    /// Once attached, every write goes here and the image is only read ([`crate::cow`]).
    overlay: Option<crate::cow::Overlay>,
    /// The image's path as the state this unit was read from names it: a resume may run on
    /// the snapshot's disk written as a new image elsewhere (`init --from`), and the state it
    /// saves again names the image as it read it.
    state_path: Option<String>,
    /// The image is one `init --from` wrote for the resume being read ([`DiskUnit::resume_on`]):
    /// the image the state must name for this unit's disk.
    made_from: Option<String>,
}

impl DasdUnit {
    /// An imageless unit at the declared default geometry.
    pub fn in_memory() -> DasdUnit {
        DasdUnit::with_geometry("6607-050", default_geometry())
    }

    pub fn with_geometry(model: impl Into<String>, geometry: DiskGeometry) -> DasdUnit {
        DasdUnit {
            model: model.into(),
            geometry,
            image: None,
            write_through: true,
            store: BTreeMap::new(),
            rcp: true,
            sink: String::new(),
            overlay: None,
            state_path: None,
            made_from: None,
        }
    }

    /// A unit backed by a file; its geometry is the DASD image's.
    pub fn on_image(model: impl Into<String>, image: DasdImage) -> DasdUnit {
        let geometry = image.geometry();
        DasdUnit { image: Some(image), ..DasdUnit::with_geometry(model, geometry) }
    }

    /// Off: the image is never written and the guest's writes live in memory
    /// for the run.
    pub fn with_write_through(mut self, on: bool) -> DasdUnit {
        self.write_through = on;
        self
    }

    /// Off: an imageless unit reads as UNFORMATTED at sector `0x50` and the
    /// driver will format it itself.
    pub fn with_rcp(mut self, on: bool) -> DasdUnit {
        self.rcp = on;
        self
    }

    pub fn image(&self) -> Option<&DasdImage> {
        self.image.as_ref()
    }

    /// Sectors the guest has written that the image does not hold.
    pub fn held_sectors(&self) -> usize {
        self.store.len()
    }

    /// Where the last [`DiskUnit::write`] / [`DiskUnit::write_pattern`] went.
    pub fn sink(&self) -> &str {
        &self.sink
    }

    fn data_bytes(&self) -> usize {
        self.geometry.data_bytes()
    }

    /// Drop a run of sectors from the write store, returning how many went.
    fn forget(&mut self, start: u64, count: u64) -> usize {
        let before = self.store.len();
        self.store.retain(|sec, _| !(start..start + count).contains(sec));
        before - self.store.len()
    }

    fn commit(&mut self, start: u64, count: usize, headers: &[u8], data: &[u8]) -> io::Result<()> {
        let (hb, db, ss) = (self.geometry.header_bytes, self.data_bytes(), self.geometry.sector_size);
        let overlay = self.overlay.clone();
        let through = if self.write_through { self.image.as_mut() } else { None };
        if let (Some(image), Some(overlay)) = (through, overlay) {
            let mut raw = vec![0u8; count * ss];
            for i in 0..count {
                raw[i * ss..i * ss + hb].copy_from_slice(&headers[i * hb..(i + 1) * hb]);
                raw[i * ss + hb..(i + 1) * ss].copy_from_slice(&data[i * db..(i + 1) * db]);
            }
            let path = image.path().to_path_buf();
            // a cluster written in part is copied up from the image under the overlay
            overlay.write(start, &raw, &mut |off, buf| image.read_at(off, buf))?;
            self.forget(start, count as u64);
            self.sink.clear();
            let _ = write!(self.sink, "overlay of image {}", path.display());
        } else if let Some(image) = self.image.as_mut().filter(|_| self.write_through) {
            let mut raw = vec![0u8; count * ss];
            for i in 0..count {
                raw[i * ss..i * ss + hb].copy_from_slice(&headers[i * hb..(i + 1) * hb]);
                raw[i * ss + hb..(i + 1) * ss].copy_from_slice(&data[i * db..(i + 1) * db]);
            }
            let off = start * ss as u64;
            let path = image.path().to_path_buf();
            image.write_at(off, &raw)?;
            // A written sector is in the image now, so a stale store entry from
            // a writes-in-memory phase must not shadow it.
            self.forget(start, count as u64);
            self.sink.clear();
            let _ = write!(self.sink, "image {}", path.display());
        } else {
            for i in 0..count {
                let mut sec = Vec::with_capacity(hb + db);
                sec.extend_from_slice(&headers[i * hb..(i + 1) * hb]);
                sec.extend_from_slice(&data[i * db..(i + 1) * db]);
                self.store.insert(start + i as u64, sec);
            }
            self.sink.clear();
            let _ = write!(self.sink, "write store ({} sector(s) held)", self.store.len());
        }
        Ok(())
    }
}

impl StorageUnit for DasdUnit {
    fn kind(&self) -> UnitKind {
        UnitKind::Disk
    }

    /// DECLARED HERE: the unit's condition, `00 80 00 00` — this literal is
    /// the whole source.  Both consumers of the `0x0200` record read bits out
    /// of it; nothing derives it from the unit's state.
    fn status(&self) -> [u8; 4] {
        [0x00, 0x80, 0x00, 0x00]
    }

    fn describe(&self) -> String {
        let mib = (self.geometry.sectors * self.geometry.sector_size as u64) >> 20;
        let backing = match (&self.image, self.write_through) {
            (Some(p), true) if self.overlay.is_some() => format!("image {} (read only; writes to a copy-on-write overlay)", p.path().display()),
            (Some(p), true) => format!("image {} (write-through)", p.path().display()),
            (Some(p), false) => format!("image {} (writes held in memory)", p.path().display()),
            (None, _) => format!(
                "in memory, {} sector(s) held{}",
                self.store.len(),
                if self.rcp { ", idle Reallocation Control Page declared" } else { "" }
            ),
        };
        format!(
            "{} disk unit, {:#x} sectors x {} B = {} MiB, {}",
            self.model, self.geometry.sectors, self.geometry.sector_size, mib, backing
        )
    }

    /// The unit's model, geometry and image by path (the image's bytes are the image's; the
    /// system checks the image is the one saved), and what it holds in memory.
    fn save_state(&self, w: &mut solstice_formats::state::Writer) -> Result<(), solstice_formats::state::StateError> {
        w.str(&self.model);
        w.put(&self.geometry);
        w.put(&self.state_path.clone().or_else(|| self.image_path()));
        w.bool(self.write_through);
        w.put(&self.store);
        w.bool(self.rcp);
        w.str(&self.sink);
        Ok(())
    }

    fn load_state(&mut self, r: &mut solstice_formats::state::Reader) -> Result<(), solstice_formats::state::StateError> {
        let model = r.str()?;
        let geometry: DiskGeometry = r.get()?;
        let image: Option<String> = r.get()?;
        // the image by its file name: which file it is, and that it is unchanged, the system
        // checks (the snapshot's disk references, by generation); an image `init --from` wrote
        // for the resume -- the disk kept in an image's snapshot table, or a copy of the one the
        // package carried -- is that disk under the machine's own name, and the state must name
        // the image it was made for
        let file = |p: &Option<String>| p.as_deref().map(|p| Path::new(p).file_name().map(|n| n.to_os_string()));
        let named = match &self.made_from {
            Some(from) => image.as_deref() == Some(from.as_str()),
            None => file(&image) == file(&self.image_path()),
        };
        if model != self.model || geometry != self.geometry || !named {
            let on = |p: &Option<String>| p.clone().unwrap_or_else(|| "no image".to_string());
            return Err(r.error(&format!("disk unit {model} on {} in the state is {} on {} here", on(&image), self.model, on(&self.image_path()))));
        }
        self.write_through = r.bool()?;
        self.store = r.get()?;
        self.rcp = r.bool()?;
        self.sink = r.str()?;
        self.state_path = image.filter(|p| Some(p) != self.image_path().as_ref());
        Ok(())
    }
}

impl DasdUnit {
    fn image_path(&self) -> Option<String> {
        self.image.as_ref().map(|i| i.path.to_string_lossy().into_owned())
    }
}

impl DiskUnit for DasdUnit {
    fn resume_on(&mut self, made: &[(PathBuf, String)]) {
        let same = |a: &Path, b: &Path| a == b || fs::canonicalize(a).ok().is_some_and(|a| fs::canonicalize(b).is_ok_and(|b| a == b));
        let image = self.image.as_ref().map(|i| i.path.clone());
        self.made_from = image.and_then(|i| made.iter().find(|(m, _)| same(m, &i)).map(|(_, from)| from.clone()));
    }

    fn state_image(&self) -> Option<String> {
        self.state_path.clone().or_else(|| self.image_path())
    }

    fn snapshot_epoch(&mut self) {
        if let Some(img) = self.image.as_mut() {
            img.snapshot_epoch();
        }
    }

    fn snapshot_image(&mut self, name: &str) -> Result<Option<String>, String> {
        if !self.write_through || self.overlay.is_some() {
            return Ok(None);
        }
        let Some(img) = self.image.as_mut() else { return Ok(None) };
        let path = img.path.display().to_string();
        let Some(q) = img.qcow2() else { return Ok(None) };
        let taken = (1..).map(|n| if n == 1 { name.to_string() } else { format!("{name}-{n}") }).find(|n| q.find(n).is_none()).expect("a free name");
        if let Err(e) = q.snapshot_create(&taken) {
            // a create can fail after the image's header names the new snapshot: the snapshot
            // is there then, and goes again so that the disks are kept all or none
            if q.find(&taken).is_none() {
                return Err(format!("DASD image {path}: {e}"));
            }
            return Err(match q.snapshot_delete(&taken) {
                Ok(()) if q.is_dirty() => format!(
                    "DASD image {path}: {e} (the snapshot {taken} it made is dropped again; the image is left marked dirty, and needs `solstice dasd repair {path}` before its next writable open)"
                ),
                Ok(()) => format!("DASD image {path}: {e} (the snapshot {taken} it made is dropped again)"),
                Err(d) => format!("DASD image {path}: {e}; the snapshot {taken} it made stays in its table: {d}"),
            });
        }
        Ok(Some(taken))
    }

    fn snapshot_drop(&mut self, name: &str) -> Result<(), String> {
        let fixed = self.snapshot_table_fixed();
        let Some(img) = self.image.as_mut() else { return Ok(()) };
        let path = img.path.display().to_string();
        let Some(q) = img.qcow2() else { return Ok(()) };
        if q.find(name).is_none() {
            return Ok(());
        }
        if let Some(why) = fixed {
            return Err(format!("{why}: the snapshot {name} stays in its table"));
        }
        q.snapshot_delete(name).map_err(|e| format!("DASD image {path}: dropping the snapshot {name}: {e}"))
    }

    fn snapshot_table_fixed(&self) -> Option<String> {
        let img = self.image.as_ref()?;
        match (self.overlay.is_some(), self.write_through) {
            (true, _) => Some(format!("DASD image {} is only read, under the debugger's copy-on-write overlay", img.path.display())),
            (false, false) => Some(format!("DASD image {} is not written by this run", img.path.display())),
            _ => None,
        }
    }

    fn snapshot_names(&mut self) -> Vec<String> {
        let Some(q) = self.image.as_mut().and_then(DasdImage::qcow2) else { return Vec::new() };
        q.snapshots().into_iter().map(|s| s.name).collect()
    }

    fn snapshot_pinned(&mut self) -> Option<u64> {
        self.image.as_mut().and_then(DasdImage::qcow2).and_then(|q| q.pinned_bytes().ok())
    }

    fn snapshot_pinned_by(&mut self, names: &[String]) -> Option<u64> {
        self.image.as_mut().and_then(DasdImage::qcow2).and_then(|q| q.pinned_by(names).ok())
    }

    fn attach_overlay(&mut self, overlay: crate::cow::Overlay) -> Result<(), String> {
        if self.image.is_none() || !self.write_through {
            return Err(format!("{} has no image it writes through", self.model));
        }
        let shape = (self.geometry.sectors, self.geometry.sector_size);
        if overlay.shape() != shape {
            return Err(format!("the overlay is {:?} sectors x bytes, the unit {shape:?}", overlay.shape()));
        }
        // the image is left as it stands under the overlay: whole, its dirty bit clear
        if let Some(q) = self.image.as_mut().and_then(DasdImage::qcow2) {
            q.flush().map_err(|e| format!("DASD image {}: {e}", q.path().display()))?;
        }
        self.overlay = Some(overlay);
        Ok(())
    }

    fn image_path(&self) -> Option<PathBuf> {
        self.image.as_ref().map(|i| i.path.clone())
    }

    fn detach_overlay(&mut self) -> Option<crate::cow::Overlay> {
        self.overlay.take()
    }

    fn geometry(&self) -> DiskGeometry {
        self.geometry
    }

    fn read(&mut self, start: u64, count: usize) -> io::Result<Sectors> {
        let (hb, db) = (self.geometry.header_bytes, self.data_bytes());
        let ss = self.geometry.sector_size;
        let mut headers = vec![0u8; count * hb];
        let mut data = vec![0u8; count * db];

        if let Some(image) = self.image.as_mut() {
            let mut raw = vec![0u8; count * ss];
            match &self.overlay {
                Some(o) => o.read(start, &mut raw, &mut |off, buf| image.read_at(off, buf))?,
                None => image.read_at(start * ss as u64, &mut raw)?,
            }
            for i in 0..count {
                // de-interleave 8 + 512 per sector
                headers[i * hb..(i + 1) * hb].copy_from_slice(&raw[i * ss..i * ss + hb]);
                data[i * db..(i + 1) * db].copy_from_slice(&raw[i * ss + hb..(i + 1) * ss]);
            }
        } else if self.rcp && (start..start + count as u64).contains(&RCP_SECTOR) {
            let page = rcp_page();
            let o = (RCP_SECTOR - start) as usize * db;
            data[o..o + page.len()].copy_from_slice(&page);
        }

        for i in 0..count {
            if let Some(sec) = self.store.get(&(start + i as u64)) {
                headers[i * hb..(i + 1) * hb].copy_from_slice(&sec[..hb]);
                data[i * db..(i + 1) * db].copy_from_slice(&sec[hb..hb + db]);
            }
        }
        Ok(Sectors { headers, data })
    }

    fn write(&mut self, start: u64, sectors: &Sectors) -> io::Result<()> {
        let (hb, db) = (self.geometry.header_bytes, self.data_bytes());
        // whole sectors: `len` a multiple of `unit` (0 only for an empty buffer)
        let whole = |len: usize, unit: usize| len.checked_rem(unit).map_or(len == 0, |r| r == 0);
        if !whole(sectors.headers.len(), hb) || !whole(sectors.data.len(), db) {
            return Err(io::Error::new(
                ErrorKind::InvalidInput,
                format!(
                    "DASD write at {start:#x}: {} header byte(s) and {} data byte(s) are not whole \
                     {hb}+{db} sectors",
                    sectors.headers.len(),
                    sectors.data.len()
                ),
            ));
        }
        let count = sectors.headers.len() / hb;
        if sectors.data.len() / db != count {
            return Err(io::Error::new(
                ErrorKind::InvalidInput,
                format!(
                    "DASD write at {start:#x}: {count} header(s) but {} data sector(s)",
                    sectors.data.len() / db
                ),
            ));
        }
        // past the unit's end: refused, as a pattern write is (the image must stay the declared
        // size; a write that grew it would make the next boot refuse the disk)
        let total = self.geometry.sectors;
        if start.checked_add(count as u64).map_or(true, |end| end > total) {
            return Err(io::Error::new(
                ErrorKind::InvalidInput,
                format!("DASD write at {start:#x}: {count} sector(s) go beyond the unit's {total:#x} sectors"),
            ));
        }
        let (headers, data) = (sectors.headers.clone(), sectors.data.clone());
        self.commit(start, count, &headers, &data)
    }

    /// `0x2101` Write Pattern Byte / `0x0500` Format.
    ///
    /// The range is clamped to the unit and a start past its end is refused.
    /// The block rule that a count
    /// of ZERO means "to the end of the unit" is a decode of the command block
    /// and so belongs to the controller, not here: `count` is taken literally.
    fn write_pattern(&mut self, start: u64, count: usize, byte: u8) -> io::Result<()> {
        let total = self.geometry.sectors;
        if start >= total {
            return Err(io::Error::new(
                ErrorKind::InvalidInput,
                format!("DASD pattern: start {start:#x} is beyond the unit's {total:#x} sectors"),
            ));
        }
        let count = (count as u64).min(total - start);
        // A written sector that has since been cleared reads as the pattern,
        // which is what a disk does.
        let dropped = self.forget(start, count);
        self.sink.clear();
        let _ = write!(self.sink, "store forgot {dropped} sector(s)");
        let ss = self.geometry.sector_size as u64;
        let overlay = self.overlay.clone();
        let through = if self.write_through { self.image.as_mut() } else { None };
        if let (Some(image), Some(overlay)) = (through, overlay) {
            overlay.fill(start, count, byte, &mut |off, buf| image.read_at(off, buf))?;
            let _ = write!(self.sink, " + overlay sectors {start:#x}..{:#x} set to {byte:02x}", start + count);
        } else if let Some(image) = self.image.as_mut().filter(|_| self.write_through) {
            let (off, n) = (start * ss, count * ss);
            image.fill(off, n, byte)?;
            let _ = write!(self.sink, " + image {off:#x}..{:#x} set to {byte:02x}", off + n);
        } else if byte != 0 {
            // The in-memory unit cannot hold a non-zero pattern over a range
            // this size, and says so.
            let _ = write!(self.sink, " -- non-zero pattern NOT kept (no writable image)");
        }
        Ok(())
    }
}

// ------------------------------------------------------------------- tests

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    thread_local! {
        /// The next lock file made on this thread fails to take its pid (a full disk).
        pub(super) static FAIL_LOCK_WRITE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
        /// Run between judging a lock stale and taking it over, once: another run's
        /// interleaving.
        #[allow(clippy::type_complexity)]
        pub(super) static BEFORE_TAKEOVER: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const { std::cell::RefCell::new(None) };
        /// This thread's opens find a file system that takes no lock on the file itself.
        pub(super) static NO_HOST_LOCK: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }

    static SEQ: AtomicU64 = AtomicU64::new(0);

    /// A path in the host's temp directory that no other test or run can
    /// collide with.  Every test that makes one removes it.
    fn temp_path(tag: &str) -> PathBuf {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!("solstice-{tag}-{}-{nanos}-{n}.img", std::process::id()))
    }

    fn remove(path: &Path) {
        let _ = fs::remove_file(path);
        let _ = fs::remove_file(lock_path_for(path));
    }

    /// A hard link is another name for the image, with a lock file of its own beside it: the
    /// image itself is held, so the second name is refused while the first holds it, and free
    /// once it is let go (#393).
    #[test]
    fn an_image_held_is_refused_by_another_name() {
        let path = temp_path("ident");
        let img = DasdImage::open(&path, small(0x40), false).unwrap();
        let hard = temp_path("ident-hard");
        fs::hard_link(&path, &hard).unwrap();
        let e = DasdImage::open(&hard, small(0x40), false).expect_err("a hard link to an image held is refused");
        assert_eq!(e.kind(), ErrorKind::WouldBlock, "{e}");
        assert!(e.to_string().contains(&format!("the same file as {}", path.display())), "{e}");
        assert!(!lock_path_for(&hard).exists(), "the refused open leaves no lock file of its own");
        let e = DasdImage::open_read_only(&hard, small(0x40)).expect_err("to read it too");
        assert_eq!(e.kind(), ErrorKind::WouldBlock, "{e}");
        let e = DasdImage::repair(&hard, true).expect_err("and to repair it");
        assert_eq!(e.kind(), ErrorKind::WouldBlock, "{e}");
        drop(img);
        DasdImage::open(&hard, small(0x40), false).expect("the image let go, the other name opens it");
        remove(&path);
        remove(&hard);
    }

    /// Another process's hold on the file, by whatever name: the host's lock on it, which a
    /// second open in this process stands in for where the host's lock is the open file's.
    #[test]
    fn an_image_another_process_holds_by_another_name_is_refused() {
        if !solstice_host::fs::locks_exclude_within_process() {
            return; // AIX: the host's lock is the process's, and this process cannot stand in
        }
        let path = temp_path("ident-other");
        drop(DasdImage::open(&path, small(0x40), false).unwrap());
        let other = OpenOptions::new().read(true).write(true).open(&path).unwrap();
        assert!(solstice_host::fs::lock_exclusive(&other));
        let e = DasdImage::open(&path, small(0x40), false).expect_err("held by another process");
        assert_eq!(e.kind(), ErrorKind::WouldBlock, "{e}");
        assert!(e.to_string().contains("another process holds the file itself"), "{e}");
        assert!(!lock_path_for(&path).exists(), "the refused open removes the lock file it made");
        solstice_host::fs::unlock(&other);
        DasdImage::open(&path, small(0x40), false).expect("let go, the image opens");
        remove(&path);
    }

    /// A file system that takes no lock on the file itself (an NFS mount without its lock
    /// service): the image opens, held by its lock file and this process's list, and the open
    /// says so in its lock note, as its read-only open and its repair do.  A second name in
    /// this process is still refused.
    #[test]
    fn an_image_on_a_file_system_without_locks_opens_with_a_note() {
        NO_HOST_LOCK.with(|n| n.set(true));
        let path = temp_path("ident-nolock");
        let img = DasdImage::open(&path, small(0x40), false).expect("no host lock is no refusal");
        let note = img.lock_note().expect("an image held without the host's lock is never silent");
        assert!(note.contains("takes no lock on the file itself"), "{note}");
        assert!(note.contains(&path.display().to_string()), "the note names the image: {note}");
        let hard = temp_path("ident-nolock-hard");
        fs::hard_link(&path, &hard).unwrap();
        let e = DasdImage::open(&hard, small(0x40), false).expect_err("this process's list still refuses another name");
        assert!(e.to_string().contains(&format!("the same file as {}", path.display())), "{e}");
        drop(img);
        let ro = DasdImage::open_read_only(&path, small(0x40)).expect("to read it");
        assert!(ro.lock_note().is_some_and(|n| n.contains("takes no lock")));
        drop(ro);
        let (_, note) = DasdImage::repair(&path, true).expect("to repair it (a new image is qcow2)");
        assert!(note.is_some_and(|n| n.contains("takes no lock")), "and the repair says so too");
        NO_HOST_LOCK.with(|n| n.set(false));
        let again = DasdImage::open(&path, small(0x40), false).unwrap();
        assert!(again.lock_note().is_none(), "with the host's lock there is nothing to say");
        drop(again);
        remove(&path);
        remove(&hard);
    }

    /// A symbolic link to the image, or one to its directory, names the one lock file: it is
    /// named from the canonical path (#393).
    #[test]
    fn a_symbolic_link_to_an_image_shares_its_lock() {
        if !solstice_host::fs::anyone_links() {
            return; // Windows: a symbolic link takes a privilege or Developer Mode
        }
        let path = temp_path("ident-sym");
        let img = DasdImage::open(&path, small(0x40), false).unwrap();
        let soft = temp_path("ident-soft");
        solstice_host::fs::symlink(&path, &soft).unwrap();
        assert_eq!(lock_path_for(&soft), lock_path_for(&path));
        let e = DasdImage::open(&soft, small(0x40), false).expect_err("a symbolic link to an image held is refused");
        assert_eq!(e.kind(), ErrorKind::WouldBlock, "{e}");
        assert!(e.to_string().contains("THIS process"), "{e}");
        let dir = temp_path("ident-dir");
        solstice_host::fs::symlink(path.parent().unwrap(), &dir).unwrap();
        let through = dir.join(path.file_name().unwrap());
        assert_eq!(lock_path_for(&through), lock_path_for(&path), "a link to the directory too");
        let not_yet = dir.join("not-made-yet.img");
        assert_eq!(lock_path_for(&not_yet), lock_path_for(&path.parent().unwrap().join("not-made-yet.img")), "and a file not made yet");
        drop(img);
        let _ = fs::remove_file(&soft);
        let _ = fs::remove_file(&dir);
        remove(&path);
    }

    /// A guard removes its own lock file only: one removed by hand and made again by another
    /// run is that run's, and stays when the first run lets go (#393).
    #[test]
    fn a_lock_file_made_again_by_another_run_is_not_removed() {
        let path = temp_path("ident-own");
        let lock = lock_path_for(&path);
        let (first, _) = take_lock_file(&path, "test", "advice").unwrap();
        fs::remove_file(&lock).unwrap();
        let (second, _) = take_lock_file(&path, "test", "advice").unwrap();
        drop(first);
        assert!(lock.exists(), "the second run's lock file stays");
        drop(second);
        assert!(!lock.exists(), "and goes when the second run lets go");
        remove(&path);
    }

    /// A fresh open removes the image and makes it anew: the new file is the one held, and the
    /// old one let go.
    #[test]
    fn a_fresh_image_is_held_anew() {
        let path = temp_path("ident-fresh");
        drop(DasdImage::open(&path, small(0x40), false).unwrap());
        let hard = temp_path("ident-fresh-hard");
        fs::hard_link(&path, &hard).unwrap();
        let img = DasdImage::open_fresh(&path, small(0x40), false).unwrap();
        // the hard link names the old file, which nobody holds now
        drop(DasdImage::open(&hard, small(0x40), false).expect("the old file is let go"));
        let again = temp_path("ident-fresh-again");
        fs::hard_link(&path, &again).unwrap();
        let e = DasdImage::open(&again, small(0x40), false).expect_err("the new file is held");
        assert_eq!(e.kind(), ErrorKind::WouldBlock, "{e}");
        drop(img);
        for p in [&path, &hard, &again] {
            remove(p);
        }
    }

    /// A small unit, so a test's image is kilobytes rather than gigabytes.
    fn small(sectors: u64) -> DiskGeometry {
        DiskGeometry { sectors, sector_size: SECTOR_SIZE, header_bytes: HEADER_BYTES }
    }

    /// `count` sectors whose header and data are all one byte.
    fn uniform(byte: u8, count: usize) -> Sectors {
        Sectors {
            headers: vec![byte; count * HEADER_BYTES],
            data: vec![byte; count * DATA_BYTES],
        }
    }

    fn sectors_of(pattern: &[(&[u8], &[u8])]) -> Sectors {
        let mut s = Sectors::default();
        for (h, d) in pattern {
            let mut hdr = h.to_vec();
            hdr.resize(HEADER_BYTES, 0);
            let mut data = d.to_vec();
            data.resize(DATA_BYTES, 0);
            s.headers.extend_from_slice(&hdr);
            s.data.extend_from_slice(&data);
        }
        s
    }

    #[test]
    fn the_declared_geometry_is_0x7d0000_sectors_of_520_bytes_and_the_status_is_00800000() {
        let d = DasdUnit::in_memory();
        assert_eq!(d.geometry().sectors, 0x7D_0000);
        assert_eq!(d.geometry().sector_size, 520);
        assert_eq!(d.geometry().header_bytes, 8);
        assert_eq!(d.geometry().data_bytes(), 512);
        assert_eq!(d.status(), [0x00, 0x80, 0x00, 0x00]);
        assert_eq!(d.kind(), UnitKind::Disk);
    }

    #[test]
    fn a_fresh_image_is_a_sparse_file_of_the_declared_size_and_reads_as_zeros() {
        let path = temp_path("sparse");
        let g = small(0x4000); // 8.3 MB declared, and none of it on the disk
        let p = DasdImage::open(&path, g, false).unwrap();
        assert!(p.was_created());
        assert_eq!(p.len_bytes().unwrap(), 0x4000 * 520);
        assert!(allocated(&path) < its_tables(&path), "a fresh DASD image allocated {} bytes; it must be its tables", allocated(&path));
        let mut d = DasdUnit::on_image("test", p);
        let s = d.read(0, 4).unwrap();
        assert_eq!(s.headers, vec![0u8; 4 * 8]);
        assert_eq!(s.data, vec![0u8; 4 * 512]);
        drop(d);
        remove(&path);
    }

    /// Bytes the host has allocated for the file (0 where it cannot tell).
    fn allocated(path: &Path) -> u64 {
        // a file system that keeps no holes (IBM i's) allocates what a file's length says:
        // there is no sparseness to measure
        if !path.parent().is_some_and(solstice_host::fs::keeps_holes) {
            return 0;
        }
        solstice_host::fs::allocated(&fs::File::open(path).unwrap()).unwrap_or(0)
    }

    /// Whether a small file in `dir` keeps its holes once it is written to.  APFS allocates a
    /// written file of up to 16 MiB whole as it is closed; a larger one keeps them.
    fn small_written_files_keep_holes(dir: &Path) -> bool {
        use std::io::Write;
        let probe = dir.join(format!(".solstice-small-holes-{}-{}", std::process::id(), SEQ.fetch_add(1, Ordering::Relaxed)));
        let kept = fs::File::create(&probe)
            .and_then(|mut f| {
                f.set_len(1 << 20)?;
                f.write_all(&[1])
            })
            .and_then(|()| solstice_host::fs::allocated_at(&probe))
            .is_ok_and(|bytes| bytes < 1 << 19);
        let _ = fs::remove_file(probe);
        kept
    }

    /// What the host may allocate, at most, for a qcow2 image holding only its tables: a few
    /// bytes in each of their clusters, or the file's length where a small file is allocated
    /// whole once written (APFS).
    fn its_tables(path: &Path) -> u64 {
        if small_written_files_keep_holes(path.parent().unwrap()) {
            return 1 << 16;
        }
        let meta = fs::metadata(path).unwrap();
        meta.len() + solstice_host::fs::block_size(&meta).unwrap_or(1 << 16)
    }

    #[test]
    fn zeros_written_or_filled_over_holes_leave_the_image_holes_and_still_clear_what_was_written() {
        let path = temp_path("zeros");
        let mut d = DasdUnit::on_image("test", DasdImage::open(&path, small(0x4000), false).unwrap());
        d.write(0x100, &uniform(0, 64)).unwrap();
        d.write_pattern(0x200, 0x1000, 0).unwrap();
        assert!(allocated(&path) < its_tables(&path), "zeros over holes allocated {} bytes", allocated(&path));
        d.write(0x300, &uniform(0x77, 8)).unwrap();
        d.write(0x300, &uniform(0, 8)).unwrap();
        assert_eq!(d.read(0x300, 8).unwrap(), uniform(0, 8), "zeros over data clear it");
        d.write(0x302, &uniform(0x77, 1)).unwrap();
        d.write_pattern(0x300, 4, 0).unwrap();
        assert_eq!(d.read(0x300, 4).unwrap(), uniform(0, 4), "a zero pattern over data clears it");
        drop(d);
        remove(&path);
    }

    /// A raw image of `g`, made as a raw one (a new image is qcow2): a sparse file of the
    /// unit's length.
    fn raw_image(path: &Path, g: DiskGeometry) -> DasdImage {
        drop(Store::create(path, g.sectors * g.sector_size as u64, Format::Raw).unwrap());
        let img = DasdImage::open(path, g, true).unwrap();
        assert_eq!(img.format(), Format::Raw);
        img
    }

    /// What the host may allocate for a file holding a few bytes of data: a block or two of its
    /// file system's, whose blocks may be as large as a 64 KiB page (tmpfs on a 64K-page kernel).
    fn a_block_or_two(path: &Path) -> u64 {
        let block = solstice_host::fs::block_size(&fs::metadata(path).unwrap()).unwrap_or(0);
        (1u64 << 16).max(2 * block)
    }

    #[test]
    fn a_zero_pattern_over_the_whole_unit_leaves_it_all_holes_at_its_full_length() {
        let path = temp_path("format-raw");
        let g = small(0x4000);
        let mut d = DasdUnit::on_image("test", raw_image(&path, g));
        d.write(0x10, &uniform(0x5a, 0x800)).unwrap();
        d.write_pattern(0, g.sectors as usize, 0).unwrap();
        assert!(allocated(&path) < a_block_or_two(&path), "a formatted unit allocated {} bytes", allocated(&path));
        assert_eq!(fs::metadata(&path).unwrap().len(), g.sectors * 520);
        assert_eq!(d.read(0x10, 2).unwrap(), uniform(0, 2));
        drop(d);
        remove(&path);
    }

    /// A raw image made all holes at another length, and cleared in part: the cleared range
    /// reads zero, the data around it stays, and blocks that were holes are not written.
    #[test]
    fn a_raw_image_empties_to_holes_and_a_partial_clear_writes_only_what_held_data() {
        let path = temp_path("raw-clear");
        let g = small(0x4000);
        let mut img = raw_image(&path, g);
        img.write_at(0x10 * 520, &[0x5a; 520 * 4]).unwrap();
        img.empty(0x2000 * 520).unwrap();
        assert_eq!(fs::metadata(&path).unwrap().len(), 0x2000 * 520, "emptied at the length asked");
        assert!(allocated(&path) < a_block_or_two(&path), "an emptied image allocated {} bytes", allocated(&path));
        let mut b = vec![1u8; 520 * 4];
        img.read_at(0x10 * 520, &mut b).unwrap();
        assert!(b.iter().all(|x| *x == 0));
        img.empty(g.sectors * 520).unwrap();
        img.write_at(0x10 * 520, &[0x5a; 520 * 4]).unwrap();
        img.clear(0x11 * 520, 520 * 2).unwrap();
        img.read_at(0x10 * 520, &mut b).unwrap();
        assert!(b[..520].iter().all(|x| *x == 0x5a) && b[520 * 3..].iter().all(|x| *x == 0x5a), "the data around the clear stays");
        assert!(b[520..520 * 3].iter().all(|x| *x == 0), "the cleared range reads zero");
        let before = allocated(&path);
        img.clear(0x1000 * 520, 0x800 * 520).unwrap();
        assert_eq!(allocated(&path), before, "a clear over holes writes nothing");
        assert_eq!(fs::metadata(&path).unwrap().len(), g.sectors * 520);
        img.clear(0, g.sectors * 520).unwrap();
        assert!(allocated(&path) < a_block_or_two(&path), "a whole clear leaves holes: {} bytes", allocated(&path));
        assert_eq!(fs::metadata(&path).unwrap().len(), g.sectors * 520);
        drop(img);
        remove(&path);
    }

    /// A raw image made by `Store::create` is a sparse file of the unit's length: a new unit's
    /// control page holds a block or two of the host's.  The unit is past 16 MiB: APFS
    /// allocates a smaller file whole once it is written.
    #[test]
    fn a_raw_image_is_created_sparse_at_the_units_length() {
        let path = temp_path("raw-create");
        let g = small(0x10000);
        let mut s = Store::create(&path, g.sectors * 520, Format::Raw).unwrap();
        assert_eq!(s.format(), Format::Raw);
        s.write_at(RCP_SECTOR * 520 + HEADER_BYTES as u64, &rcp_page()).unwrap();
        drop(s);
        assert_eq!(fs::metadata(&path).unwrap().len(), g.sectors * 520);
        assert!(allocated(&path) < a_block_or_two(&path), "{} allocated", allocated(&path));
        assert!(Store::create(&path, 520, Format::Raw).is_err(), "never over an existing file");
        remove(&path);
    }

    #[test]
    fn a_zero_pattern_over_the_whole_unit_leaves_a_qcow2_image_its_tables_at_the_units_length() {
        let path = temp_path("format");
        let g = small(0x4000);
        let mut d = DasdUnit::on_image("test", DasdImage::open(&path, g, true).unwrap());
        d.write(0x10, &uniform(0x5a, 0x800)).unwrap();
        d.write_pattern(0, g.sectors as usize, 0).unwrap();
        assert!(allocated(&path) < its_tables(&path), "a formatted unit allocated {} bytes", allocated(&path));
        assert!(fs::metadata(&path).unwrap().len() < 1 << 20, "a blank qcow2 image is its tables");
        assert_eq!(d.image().unwrap().len_bytes().unwrap(), g.sectors * 520);
        assert_eq!(d.read(0x10, 2).unwrap(), uniform(0, 2));
        drop(d);
        remove(&path);
    }

    #[test]
    fn a_write_then_a_read_round_trips_through_the_eight_plus_512_de_interleave() {
        let path = temp_path("roundtrip");
        let mut d = DasdUnit::on_image("test", DasdImage::open(&path, small(0x100), false).unwrap());
        let w = sectors_of(&[(&[1, 2, 3, 4, 5, 6, 7, 8], &[0xaa; 512]), (&[9; 8], &[0xbb; 512])]);
        d.write(7, &w).unwrap();
        let r = d.read(7, 2).unwrap();
        assert_eq!(r, w);
        // and the file holds them interleaved, header first, 520 bytes apart
        let mut raw = vec![0u8; 520 * 2];
        d.image.as_mut().unwrap().read_at(7 * 520, &mut raw).unwrap();
        assert_eq!(&raw[0..8], &[1, 2, 3, 4, 5, 6, 7, 8]);
        assert_eq!(raw[8], 0xaa);
        assert_eq!(&raw[520..528], &[9u8; 8]);
        assert_eq!(raw[528], 0xbb);
        drop(d);
        remove(&path);
    }

    #[test]
    fn an_imageless_unit_declares_the_reallocation_control_page_at_data_plus_zero_of_sector_0x50() {
        let mut d = DasdUnit::in_memory();
        let s = d.read(0x50, 8).unwrap(); // the driver reads page 10 = sectors 0x50..0x57
        assert_eq!(&s.data[0..32], &RCP_SIGNATURE);
        assert_eq!(&s.data[0x30..0x32], &[0x00, 0x01]); // idle
        assert_eq!(&s.headers[..], &[0u8; 64][..], "the header buffer stays zero");
        // the neighbouring sectors are untouched zeros
        assert_eq!(&s.data[512..1024], &[0u8; 512][..]);
        // and reading a window that does not contain sector 0x50 sees nothing
        let s = d.read(0x48, 8).unwrap();
        assert_eq!(s.data, vec![0u8; 8 * 512]);
    }

    #[test]
    fn an_imaged_unit_serves_the_image_and_never_overlays_the_control_page() {
        let path = temp_path("no-rcp");
        // created WITHOUT the control page: the file is the unit, and it is unformatted
        let mut d = DasdUnit::on_image("test", DasdImage::open(&path, small(0x100), false).unwrap());
        let s = d.read(RCP_SECTOR, 1).unwrap();
        assert_eq!(s.data, vec![0u8; 512], "an image with no page must read as UNFORMATTED");
        drop(d);
        remove(&path);

        // created WITH it: the page is in the file, not an overlay
        let path = temp_path("rcp");
        let p = DasdImage::open(&path, small(0x100), true).unwrap();
        let mut d = DasdUnit::on_image("test", p).with_rcp(false);
        let s = d.read(RCP_SECTOR, 1).unwrap();
        assert_eq!(&s.data[0..32], &RCP_SIGNATURE);
        drop(d);
        remove(&path);
    }

    #[test]
    fn write_skip_mask_writes_only_the_selected_pages_from_a_packed_buffer() {
        // The shape: one mask byte per PAGE of 8 sectors, and the DATA-OUT
        // carries ONLY the selected pages, packed in mask order.  Pages 0 and 3
        // of the range are selected, so the packed buffer is 16 sectors and
        // lands at start+0 and start+24.
        let mut d = DasdUnit::in_memory();
        let g = d.geometry();
        let per_page = 8usize;
        let pages = [0xffu8, 0x00, 0x00, 0xff];
        let n = 2 * per_page;
        let packed = Sectors {
            headers: (0..n * g.header_bytes).map(|i| (i % 251) as u8).collect(),
            data: (0..n * g.data_bytes()).map(|i| (i % 253) as u8).collect(),
        };
        d.write_skip_mask(0x20, &pages, &packed).unwrap();

        let first = d.read(0x20, per_page).unwrap();
        assert_eq!(first.headers, packed.headers[..per_page * g.header_bytes]);
        assert_eq!(first.data, packed.data[..per_page * g.data_bytes()]);
        let fourth = d.read(0x20 + 3 * per_page as u64, per_page).unwrap();
        assert_eq!(fourth.headers, packed.headers[per_page * g.header_bytes..]);
        assert_eq!(fourth.data, packed.data[per_page * g.data_bytes()..]);
        // The two skipped pages are untouched.
        let skipped = d.read(0x20 + per_page as u64, 2 * per_page).unwrap();
        assert!(skipped.headers.iter().all(|b| *b == 0) && skipped.data.iter().all(|b| *b == 0));
    }

    #[test]
    fn write_skip_mask_refuses_a_shape_it_has_not_decoded_rather_than_writing_part_of_it() {
        let mut d = DasdUnit::in_memory();
        let g = d.geometry();
        let one = Sectors {
            headers: vec![0; 8 * g.header_bytes],
            data: vec![0; 8 * g.data_bytes()],
        };
        // A mask byte that is neither 0x00 nor 0xff.
        assert!(d.write_skip_mask(0, &[0xff, 0x0f], &one).is_err());
        // A packed buffer that does not match the selected page count.
        assert!(d.write_skip_mask(0, &[0xff, 0xff], &one).is_err());
        // An empty or over-long mask.
        assert!(d.write_skip_mask(0, &[], &one).is_err());
        assert!(d.write_skip_mask(0, &[0xff; 33], &one).is_err());
        // Nothing was written by any of the refusals.
        let r = d.read(0, 8).unwrap();
        assert!(r.data.iter().all(|b| *b == 0));
    }

    #[test]
    fn a_pattern_fill_sets_its_range_and_leaves_the_sectors_on_either_side_untouched() {
        let path = temp_path("pattern");
        let mut d = DasdUnit::on_image("test", DasdImage::open(&path, small(0x100), false).unwrap());
        d.write(0x10, &uniform(0x11, 4)).unwrap();
        d.write_pattern(0x11, 2, 0x5a).unwrap();

        let r = d.read(0x10, 4).unwrap();
        assert_eq!(r.data[0..512], [0x11; 512][..], "the sector before the range");
        assert_eq!(r.headers[8..16], [0x5a; 8][..], "the pattern covers the header bytes too");
        assert_eq!(r.data[512..1024], [0x5a; 512][..]);
        assert_eq!(r.data[1024..1536], [0x5a; 512][..]);
        assert_eq!(r.data[1536..2048], [0x11; 512][..], "the sector after the range");
        drop(d);
        remove(&path);
    }

    #[test]
    fn a_pattern_fill_makes_the_write_store_forget_its_range_so_the_sectors_read_as_the_pattern() {
        let mut d = DasdUnit::with_geometry("test", small(0x100));
        d.write(0x30, &uniform(0x11, 2)).unwrap();
        assert_eq!(d.held_sectors(), 2);
        d.write_pattern(0x30, 1, 0).unwrap();
        assert_eq!(d.held_sectors(), 1);
        let r = d.read(0x30, 2).unwrap();
        assert_eq!(r.data[0..512], [0u8; 512][..], "the cleared sector reads as the pattern");
        assert_eq!(r.data[512..1024], [0x11; 512][..], "the sector after it is still held");
        // a non-zero pattern on an imageless unit is NOT kept, and says so
        d.write_pattern(0x30, 1, 0x7e).unwrap();
        assert!(d.sink().contains("NOT kept"), "sink was {:?}", d.sink());
        assert!(d.write_pattern(0x100, 1, 0).is_err(), "a start beyond the unit is refused");
    }

    #[test]
    fn with_write_through_off_the_image_is_never_written_but_the_guest_reads_back_what_it_wrote() {
        let path = temp_path("ro");
        let mut d = DasdUnit::on_image("test", DasdImage::open(&path, small(0x100), false).unwrap())
            .with_write_through(false);
        d.write(3, &sectors_of(&[(&[0xc3; 8], &[0xc3; 512])])).unwrap();
        assert_eq!(d.read(3, 1).unwrap().data[0], 0xc3, "the store answers the read");
        assert_eq!(d.held_sectors(), 1);
        let mut raw = vec![0u8; 520];
        d.image.as_mut().unwrap().read_at(3 * 520, &mut raw).unwrap();
        assert_eq!(raw, vec![0u8; 520], "the image itself is still holes");
        drop(d);
        remove(&path);
    }

    #[test]
    fn a_second_open_of_the_same_image_is_refused_until_the_first_is_dropped() {
        let path = temp_path("lock");
        let first = DasdImage::open(&path, small(0x40), false).unwrap();
        let second = DasdImage::open(&path, small(0x40), false);
        let e = second.expect_err("two runs must not share a DASD image");
        assert_eq!(e.kind(), ErrorKind::WouldBlock);
        assert!(e.to_string().contains("locked by another run"));
        drop(first);
        let third = DasdImage::open(&path, small(0x40), false).expect("the lock is released on drop");
        assert!(!third.was_created(), "the file itself survived the first open");
        assert!(third.lock_note().is_none(), "a free lock is not a takeover");
        drop(third);
        remove(&path);
    }

    /// A lock naming a pid that no longer exists is LITTER, not exclusion: the
    /// run that left it is gone and the DASD image is free.  Taking it over
    /// silently would be the same bug from the other side, so the takeover is a
    /// line.
    #[test]
    fn a_lock_naming_a_dead_pid_is_taken_over_and_says_whose_it_was() {
        let path = temp_path("stale");
        let lock = lock_path_for(&path);
        // pid 999999 is above the default pid_max (4194304 is the ceiling, but
        // nothing has allocated this one in a container that just booted); the
        // test asserts it is absent rather than assuming it.
        let dead = 999_999u32;
        if pid_alive(dead) {
            remove(&path);
            return; // vanishingly unlikely; refusing to assert a false thing
        }
        fs::write(&lock, format!("solstice pid {dead} holds {}\n", path.display())).unwrap();
        let img = DasdImage::open(&path, small(0x40), false).expect("a stale lock must be taken");
        let note = img.lock_note().expect("a takeover is never silent");
        assert!(note.contains("STALE LOCK"), "note was {note:?}");
        assert!(note.contains(&dead.to_string()), "the note must name the dead pid: {note:?}");
        // and the lock now names US, so the next run's check is against a live pid
        assert_eq!(lock_pid(&lock), Some(std::process::id()));
        drop(img);
        assert!(!lock.exists(), "dropping the image releases the lock it took over");
        // a repair that takes a stale lock over says so too
        fs::write(&lock, format!("solstice pid {dead} holds {}\n", path.display())).unwrap();
        let (r, note) = DasdImage::repair(&path, false).unwrap();
        assert!(!r.changed());
        let note = note.expect("a repair's takeover is never silent");
        assert!(note.contains("STALE LOCK") && note.contains(&dead.to_string()), "note was {note:?}");
        assert!(!lock.exists(), "the repair releases the lock it took over");
        remove(&path);
    }

    /// Two runs judge the same stale lock: the first takes it over while the second is between
    /// reading the dead pid and taking it over.  The second must refuse and leave the first's
    /// fresh lock where it is, not remove it and take one of its own beside it.
    #[test]
    fn two_runs_judging_one_stale_lock_take_it_over_once() {
        let path = temp_path("stale-race");
        let lock = lock_path_for(&path);
        let dead = 999_999u32;
        if pid_alive(dead) {
            remove(&path);
            return;
        }
        fs::write(&lock, format!("solstice pid {dead} holds {}\n", path.display())).unwrap();
        let first: std::rc::Rc<std::cell::RefCell<Option<LockGuard>>> = Default::default();
        let slot = first.clone();
        let p = path.clone();
        BEFORE_TAKEOVER.with(|h| {
            *h.borrow_mut() = Some(Box::new(move || {
                let (guard, note) = take_lock_file(&p, "test", "advice").expect("the first run takes the stale lock");
                assert!(note.is_some_and(|n| n.contains("STALE LOCK")));
                *slot.borrow_mut() = Some(guard);
            }))
        });
        let e = take_lock_file(&path, "test", "advice").expect_err("the second run must not take a lock the first holds");
        assert_eq!(e.kind(), ErrorKind::WouldBlock, "{e}");
        assert!(first.borrow().is_some(), "the first run ran in between");
        assert!(lock.exists(), "the first run's lock is still there");
        assert_eq!(lock_pid(&lock), Some(std::process::id()), "and it is the first run's");
        let mut takeover = lock.as_os_str().to_os_string();
        takeover.push(".takeover");
        assert!(!PathBuf::from(takeover).exists(), "no takeover lock is left behind");
        drop(first.borrow_mut().take());
        assert!(!lock.exists());
        remove(&path);
    }

    /// A takeover in progress (its lock there, its holder running) is waited for, not raced.
    #[test]
    fn a_takeover_in_progress_is_refused() {
        let path = temp_path("takeover-busy");
        let lock = lock_path_for(&path);
        let dead = 999_999u32;
        if pid_alive(dead) {
            remove(&path);
            return;
        }
        fs::write(&lock, format!("solstice pid {dead} holds {}\n", path.display())).unwrap();
        let mut takeover = lock.as_os_str().to_os_string();
        takeover.push(".takeover");
        let takeover = PathBuf::from(takeover);
        fs::write(&takeover, format!("solstice pid {} holds {}\n", std::process::id(), path.display())).unwrap();
        let e = take_lock_file(&path, "test", "advice").expect_err("a takeover in progress");
        assert!(e.to_string().contains("being taken over"), "{e}");
        assert_eq!(lock_pid(&lock), Some(dead), "the stale lock is left to the takeover's holder");
        let _ = fs::remove_file(&takeover);
        let _ = fs::remove_file(&lock);
        remove(&path);
    }

    /// A takeover lock a run left when it died mid-takeover (its pid gone too) is judged as a
    /// lock is: taken over, said in the note, and nothing is left behind.  Takeover locks left
    /// deeper than a few in a row are refused, naming them.
    #[test]
    fn a_stale_takeover_lock_is_taken_over_too() {
        let path = temp_path("takeover-stale");
        let lock = lock_path_for(&path);
        let dead = 999_999u32;
        if pid_alive(dead) {
            remove(&path);
            return;
        }
        let stale = format!("solstice pid {dead} holds {}\n", path.display());
        let takeover = takeover_path(&lock);
        fs::write(&lock, &stale).unwrap();
        fs::write(&takeover, &stale).unwrap();
        let (guard, note) = take_lock_file(&path, "test", "advice").expect("both stale: taken over");
        let note = note.expect("a takeover is never silent");
        assert!(note.contains("STALE LOCK") && note.contains(&takeover.display().to_string()), "{note}");
        assert_eq!(lock_pid(&lock), Some(std::process::id()));
        assert!(!takeover.exists() && !takeover_path(&takeover).exists(), "no takeover lock is left behind");
        drop(guard);
        // too deep: refused, naming the deepest
        let mut deep = vec![lock.clone()];
        for _ in 0..TAKEOVER_DEPTH {
            let next = takeover_path(deep.last().unwrap());
            deep.push(next);
        }
        for p in &deep {
            fs::write(p, &stale).unwrap();
        }
        let e = take_lock_file(&path, "test", "advice").expect_err("too deep");
        assert!(e.to_string().contains("were all left by runs that are gone"), "{e}");
        for p in &deep {
            assert_eq!(lock_pid(p), Some(dead), "nothing removed: {}", p.display());
            let _ = fs::remove_file(p);
        }
        remove(&path);
    }

    /// A lock file whose pid could not be written is removed again: left, it names no pid and
    /// refuses every later run.
    #[test]
    fn a_lock_that_could_not_take_its_pid_is_not_left_behind() {
        let path = temp_path("lock-enospc");
        let lock = lock_path_for(&path);
        FAIL_LOCK_WRITE.with(|f| f.set(true));
        let e = take_lock_file(&path, "test", "advice").expect_err("the write fails");
        assert!(e.to_string().contains("no space"), "{e}");
        assert!(!lock.exists(), "the half-made lock is removed");
        let (guard, note) = take_lock_file(&path, "test", "advice").expect("the next run is not refused");
        assert!(note.is_none());
        drop(guard);
        remove(&path);
    }

    /// The other direction, and the one that matters: a live holder is still a
    /// holder.  This process is the one pid we can prove is alive.
    #[test]
    fn a_lock_naming_a_live_pid_is_refused_rather_than_taken() {
        let path = temp_path("live-lock");
        let lock = lock_path_for(&path);
        fs::write(&lock, format!("solstice pid {} holds {}\n", std::process::id(), path.display()))
            .unwrap();
        let e = DasdImage::open(&path, small(0x40), false)
            .expect_err("a lock held by a running process must be refused");
        assert_eq!(e.kind(), ErrorKind::WouldBlock);
        assert!(e.to_string().contains("which is running"), "{e}");
        assert!(e.to_string().contains("THIS process"), "{e}");
        // A lock that names NO pid cannot be judged stale, so it is refused too.
        fs::write(&lock, "some other program's lock file\n").unwrap();
        let e = DasdImage::open(&path, small(0x40), false)
            .expect_err("a lock we cannot explain must be refused");
        assert!(e.to_string().contains("names no pid"), "{e}");
        remove(&path);
    }

    /// The explicit-release half: a released lock is gone from the filesystem
    /// and the next open is an ordinary one, not a takeover.
    #[test]
    fn releasing_an_image_removes_its_lock_file_and_the_next_open_is_clean() {
        let path = temp_path("release");
        let lock = lock_path_for(&path);
        let first = DasdImage::open(&path, small(0x40), false).unwrap();
        assert!(lock.exists(), "the lock file IS the lock");
        drop(first);
        assert!(!lock.exists(), "a released lock leaves nothing behind for the next run to judge");
        let second = DasdImage::open(&path, small(0x40), false).expect("re-open after release");
        assert!(second.lock_note().is_none(), "a clean release is not a stale takeover");
        drop(second);
        remove(&path);
    }

    #[test]
    fn open_fresh_recreates_the_image_and_a_plain_open_keeps_what_the_last_run_left() {
        let path = temp_path("fresh");
        let g = small(0x40);
        let mut d = DasdUnit::on_image("test", DasdImage::open(&path, g, false).unwrap());
        d.write(2, &sectors_of(&[(&[0xde; 8], &[0xad; 512])])).unwrap();
        drop(d);

        let mut d = DasdUnit::on_image("test", DasdImage::open(&path, g, false).unwrap());
        assert_eq!(d.read(2, 1).unwrap().data[0], 0xad, "a reopen boots the disk it left behind");
        drop(d);

        let mut d = DasdUnit::on_image("test", DasdImage::open_fresh(&path, g, false).unwrap());
        assert_eq!(d.read(2, 1).unwrap().data[0], 0, "a cold disk");
        drop(d);
        remove(&path);
    }

    #[test]
    fn a_read_past_the_end_of_a_short_image_is_zero_padded_rather_than_an_error() {
        let path = temp_path("short");
        let g = small(4);
        let p = DasdImage::open(&path, g, false).unwrap();
        let mut d = DasdUnit::on_image("test", p);
        let s = d.read(2, 4).unwrap(); // two sectors past the end of the file
        assert_eq!(s.headers, vec![0u8; 32]);
        assert_eq!(s.data, vec![0u8; 4 * 512]);
        drop(d);
        remove(&path);
    }

    #[test]
    fn a_write_whose_buffers_are_not_whole_sectors_is_refused_rather_than_truncated() {
        let mut d = DasdUnit::in_memory();
        let bad = Sectors { headers: vec![0; 8], data: vec![0; 500] };
        assert_eq!(d.write(0, &bad).unwrap_err().kind(), ErrorKind::InvalidInput);
        let mismatched = Sectors { headers: vec![0; 16], data: vec![0; 512] };
        assert_eq!(d.write(0, &mismatched).unwrap_err().kind(), ErrorKind::InvalidInput);
    }

    #[test]
    fn the_control_page_is_the_ebcdic_signature_and_an_idle_state_of_one() {
        let page = rcp_page();
        assert_eq!(page.len(), 0x32);
        assert_eq!(&page[0..32], &RCP_SIGNATURE);
        assert_eq!(&page[0x20..0x30], &[0u8; 16]);
        assert_eq!(u16::from_be_bytes([page[0x30], page[0x31]]), RCP_IDLE_STATE);
        // "Reallocation Control Page" blank-padded: the last seven bytes are EBCDIC blanks
        assert_eq!(&page[25..32], &[0x40u8; 7]);
    }

    #[test]
    fn with_an_overlay_the_image_and_its_generation_are_never_written_and_reads_see_the_writes() {
        let path = temp_path("overlay");
        let dir = PathBuf::from(format!("{}.cow", path.display()));
        let g = small(0x200);
        let mut d = DasdUnit::on_image("test", DasdImage::open(&path, g, true).unwrap()).with_write_through(true);
        d.write(0x10, &uniform(0x11, 2)).unwrap();
        let o = crate::cow::Overlay::create(&dir, "unit0", g.sectors, g.sector_size).unwrap();
        assert!(d.attach_overlay(crate::cow::Overlay::create(&dir, "small", 0x100, g.sector_size).unwrap()).is_err(), "another size");
        d.attach_overlay(o.clone()).unwrap();
        // the image as the overlay leaves it: brought to a clean point when it was attached
        let (before, gen) = (fs::read(&path).unwrap(), generation(&path));
        assert_eq!(gen, 1);
        assert_eq!(before[72 + 7] & 1, 0, "its dirty bit clear");
        d.snapshot_epoch();
        d.write(0x11, &uniform(0x22, 2)).unwrap();
        d.write_pattern(0x40, 4, 0x33).unwrap();
        d.write_pattern(0x10, 1, 0).unwrap();
        let got = d.read(0x10, 3).unwrap();
        assert_eq!(&got.data[..512], &[0u8; 512][..], "the zero fill");
        assert_eq!(&got.data[512..], &[0x22u8; 1024][..]);
        assert_eq!(d.read(0x41, 1).unwrap(), uniform(0x33, 1));
        assert_eq!(d.read(0x13, 1).unwrap(), uniform(0, 1), "the image under the overlay");
        assert_eq!((fs::read(&path).unwrap(), generation(&path)), (before.clone(), gen), "the image is untouched");
        assert!(d.sink().starts_with("store forgot"), "{}", d.sink());
        assert!(d.describe().contains("copy-on-write overlay"), "{}", d.describe());
        // taken off again: the writes go to the image as before
        assert!(d.detach_overlay().is_some() && d.detach_overlay().is_none());
        assert!(!d.describe().contains("copy-on-write overlay"), "{}", d.describe());
        d.write(0x50, &uniform(0x44, 1)).unwrap();
        assert_ne!(fs::read(&path).unwrap(), before, "the image written");
        drop(d);
        drop(o);
        remove(&path);
        let _ = fs::remove_file(generation_path(&path));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_generation_is_written_whole_through_a_temporary_file_never_in_place() {
        let path = temp_path("gen");
        let gen = generation_path(&path);
        let mut tmp = gen.as_os_str().to_os_string();
        tmp.push(".tmp");
        let tmp = PathBuf::from(tmp);
        fs::write(&gen, "7\n").unwrap();
        // what a write cut short by a host crash leaves: a torn temporary file, the
        // generation itself whole
        fs::write(&tmp, "1").unwrap();
        assert_eq!(generation(&path), 7);
        let mut d = DasdImage::open(&path, small(0x40), false).unwrap();
        d.write_at(0, &[0x5A; 512]).unwrap();
        assert_eq!(fs::read_to_string(&gen).unwrap(), "8\n");
        assert!(!tmp.exists(), "the temporary file was renamed over the generation");
        drop(d);
        remove(&path);
        let _ = fs::remove_file(&gen);
    }
}

#[cfg(test)]
mod image_write_tests {
    use super::*;

    /// The path a live run takes: a unit backed by a FILE, written through,
    /// then the FILE read back independently.  An in-memory unit cannot show a
    /// run that served its writes and left the image zero.
    #[test]
    fn a_write_through_unit_puts_the_sector_in_the_file() {
        let path = std::env::temp_dir().join(format!("solstice-wt-{}.img", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(path.with_extension("img.lock"));
        let g = DiskGeometry { sectors: 0x200, sector_size: 520, header_bytes: 8 };
        {
            let img = DasdImage::open_fresh(&path, g, true).expect("fresh image");
            let mut d = DasdUnit::on_image("test", img).with_write_through(true);
            let n = 8usize;
            let s = Sectors {
                headers: (0..n * 8).map(|i| (i + 1) as u8).collect(),
                data: {
                    let mut v = vec![0u8; n * 512];
                    v[0..8].copy_from_slice(&0xda5d_da5d_da5d_da5du64.to_be_bytes());
                    v
                },
            };
            d.write(0x58, &s).expect("the write is accepted");
        }
        // Reopened independently: what a run's DASD image really holds.
        let mut f = Store::open(&path, false).expect("the image exists");
        let mut buf = [0u8; 24];
        f.read_at(0x58 * 520, &mut buf).unwrap();
        assert_eq!(&buf[0..8], &[1, 2, 3, 4, 5, 6, 7, 8], "the sector header reached the file");
        assert_eq!(
            &buf[8..16],
            &0xda5d_da5d_da5d_da5du64.to_be_bytes(),
            "the sector DATA reached the file"
        );
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(path.with_extension("img.lock"));
    }

}

#[cfg(test)]
mod format_tests {
    use super::*;

    fn temp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("solstice-format-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    /// A new image is qcow2 whatever its name; a raw image already there stays raw, and both
    /// hold the same bytes of the unit.
    #[test]
    fn the_format_is_read_from_the_file_never_from_its_name() {
        let d = temp("detect");
        let g = DiskGeometry { sectors: 0x800, sector_size: SECTOR_SIZE, header_bytes: HEADER_BYTES };
        let new = d.join("dasd0.img");
        let raw = d.join("dasd1.qcow2");
        {
            let f = File::create(&raw).unwrap();
            f.set_len(g.sectors * SECTOR_SIZE as u64).unwrap();
        }
        let sector = vec![0x6Bu8; SECTOR_SIZE];
        let mut read = Vec::new();
        for (p, want) in [(&new, Format::Qcow2), (&raw, Format::Raw)] {
            let mut img = DasdImage::open(p, g, true).unwrap();
            assert_eq!(img.format(), want, "{}", p.display());
            assert_eq!(img.len_bytes().unwrap(), g.sectors * SECTOR_SIZE as u64);
            assert_eq!(img.qcow2().is_some(), want == Format::Qcow2);
            img.write_at(0x123 * SECTOR_SIZE as u64, &sector).unwrap();
            drop(img);
            assert_eq!(Format::of(p).unwrap(), want);
            let mut b = vec![0u8; g.sectors as usize * SECTOR_SIZE];
            Store::open(p, false).unwrap().read_at(0, &mut b).unwrap();
            read.push(b);
        }
        assert_eq!(read[0][0x123 * SECTOR_SIZE..0x124 * SECTOR_SIZE], sector[..]);
        // the new image carries the control page; otherwise the two units are the same bytes
        let rcp = (RCP_SECTOR as usize * SECTOR_SIZE + HEADER_BYTES)..(RCP_SECTOR as usize * SECTOR_SIZE + HEADER_BYTES + 0x32);
        read[0][rcp.clone()].fill(0);
        assert!(read[0] == read[1]);
        let _ = fs::remove_dir_all(&d);
    }

    /// A unit over a qcow2 image keeps a snapshot in its table, under a free name; over a raw
    /// image, or under an overlay, it keeps none.
    #[test]
    fn a_unit_keeps_a_snapshot_in_a_qcow2_image_only() {
        let d = temp("unit-snapshot");
        let g = DiskGeometry { sectors: 0x800, sector_size: SECTOR_SIZE, header_bytes: HEADER_BYTES };
        let mut u = DasdUnit::on_image("6607-050", DasdImage::open(&d.join("q.img"), g, true).unwrap());
        assert_eq!(u.snapshot_image("snap").unwrap().as_deref(), Some("snap"));
        assert_eq!(u.snapshot_image("snap").unwrap().as_deref(), Some("snap-2"), "the name taken already");
        let names: Vec<String> = u.image.as_mut().unwrap().qcow2().unwrap().snapshots().into_iter().map(|s| s.name).collect();
        assert_eq!(names, ["snap", "snap-2"]);
        let o = crate::cow::Overlay::create(&d.join("cow"), "unit0", g.sectors, g.sector_size).unwrap();
        u.attach_overlay(o).unwrap();
        assert_eq!(u.snapshot_image("snap").unwrap(), None, "the image is not written under an overlay");
        drop(u);
        let raw = d.join("r.img");
        File::create(&raw).unwrap().set_len(g.sectors * SECTOR_SIZE as u64).unwrap();
        let mut r = DasdUnit::on_image("6607-050", DasdImage::open(&raw, g, true).unwrap());
        assert_eq!(r.snapshot_image("snap").unwrap(), None);
        assert_eq!(DasdUnit::in_memory().snapshot_image("snap").unwrap(), None);
        let _ = fs::remove_dir_all(&d);
    }

    /// A unit whose snapshot fails after the image's header named it drops the snapshot again, or
    /// says it stays when that fails too: an error from `snapshot_image` never leaves a snapshot it
    /// does not name, wherever the write failed.  One write failing alone, the snapshot is dropped
    /// again: the image is whole (its counts as its tables call for, qemu-img finds no errors) but
    /// left marked dirty, as the error says, so it is refused to write until it is repaired.
    #[test]
    fn a_unit_whose_snapshot_fails_keeps_none() {
        let d = temp("unit-snapshot-fails");
        let g = DiskGeometry { sectors: 0x800, sector_size: SECTOR_SIZE, header_bytes: HEADER_BYTES };
        let mut stayed = 0;
        for n in 0.. {
            let mut u = DasdUnit::on_image("6607-050", DasdImage::open(&d.join(format!("q{n}.img")), g, true).unwrap());
            // a snapshot before: the new table replaces one, which is freed once the header names it
            assert_eq!(u.snapshot_image("first").unwrap().as_deref(), Some("first"));
            crate::qcow2::FAULT.with(|f| f.set(Some(n)));
            let r = u.snapshot_image("snap");
            crate::qcow2::FAULT.with(|f| f.set(None));
            let Err(e) = r else { break };
            let there = u.image.as_mut().unwrap().qcow2().unwrap().find("snap").is_some();
            assert_eq!(there, e.contains("stays in its table"), "failed at write {n}: {e}");
            if there {
                // the write that failed fails every later one too, the drop's among them; once
                // the image writes again, the snapshot the error named drops
                stayed += 1;
                u.snapshot_drop("snap").unwrap();
            }
        }
        assert!(stayed > 0, "no write failed after the header named the snapshot");
        let mut dropped = 0;
        for n in 0.. {
            let p = d.join(format!("once{n}.img"));
            let mut u = DasdUnit::on_image("6607-050", DasdImage::open(&p, g, true).unwrap());
            assert_eq!(u.snapshot_image("first").unwrap().as_deref(), Some("first"));
            crate::qcow2::FAULT_ONCE.with(|o| o.set(true));
            crate::qcow2::FAULT.with(|f| f.set(Some(n)));
            let r = u.snapshot_image("snap");
            crate::qcow2::FAULT.with(|f| f.set(None));
            crate::qcow2::FAULT_ONCE.with(|o| o.set(false));
            let Err(e) = r else { break };
            let q = u.image.as_mut().unwrap().qcow2().unwrap();
            assert!(q.find("snap").is_none(), "failed at write {n} alone: the snapshot goes again: {e}");
            if !e.contains("dropped again") {
                continue;
            }
            dropped += 1;
            assert!(q.is_dirty(), "failed at write {n}: {e}");
            assert!(e.contains(&format!("needs `solstice dasd repair {}` before its next writable open", p.display())), "{e}");
            drop(u);
            let mut q = crate::qcow2::Qcow2::open(&p, false).unwrap();
            assert!(q.is_dirty());
            assert_eq!(q.check().unwrap(), vec![], "failed at write {n}: every cluster counted as its references call for");
            assert_eq!(q.snapshots().into_iter().map(|s| s.name).collect::<Vec<_>>(), ["first"]);
            drop(q);
            if solstice_host::tool::Tool::QemuImg.found() {
                let out = solstice_host::tool::Tool::QemuImg.command().args(["check", p.to_str().unwrap()]).output().unwrap();
                let text = String::from_utf8_lossy(&out.stdout);
                assert!(out.status.success() && text.contains("No errors"), "failed at write {n}: {text}");
            }
            let refused = Store::open(&p, true).unwrap_err().to_string();
            assert!(refused.contains("a change to them failed part way") && refused.contains("solstice dasd repair"), "{refused}");
            let (r, _) = DasdImage::repair(&p, false).unwrap();
            assert!(r.was_dirty, "{r:?}");
            drop(DasdImage::open(&p, g, true).unwrap());
        }
        assert!(dropped > 0, "no single failed write left the snapshot to drop again");
        let _ = fs::remove_dir_all(&d);
    }

    /// A unit read from a state over the snapshot's disk written as a new image elsewhere
    /// (`init --from`) saves the state again naming the image as it read it: a resume's
    /// round trip holds.
    #[test]
    fn a_unit_read_over_an_image_elsewhere_saves_the_state_as_it_read_it() {
        use solstice_formats::state::{Reader, Writer};
        let d = temp("state-path");
        let g = DiskGeometry { sectors: 0x800, sector_size: SECTOR_SIZE, header_bytes: HEADER_BYTES };
        fs::create_dir_all(d.join("a")).unwrap();
        fs::create_dir_all(d.join("elsewhere")).unwrap();
        let mut w = Writer::new();
        DasdUnit::on_image("6607-050", DasdImage::open(&d.join("a/dasd0.img"), g, true).unwrap()).save_state(&mut w).unwrap();
        let saved = w.into_bytes();
        let mut u = DasdUnit::on_image("6607-050", DasdImage::open(&d.join("elsewhere/dasd0.img"), g, true).unwrap());
        u.load_state(&mut Reader::new(&saved, "test")).unwrap();
        let mut again = Writer::new();
        u.save_state(&mut again).unwrap();
        assert_eq!(again.into_bytes(), saved);
        let mut other = DasdUnit::on_image("6607-050", DasdImage::open(&d.join("elsewhere/dasd1.img"), g, true).unwrap());
        assert!(other.load_state(&mut Reader::new(&saved, "test")).is_err(), "another file name is another disk");
        let _ = fs::remove_dir_all(&d);
    }

    /// A unit declared larger than its qcow2 image grows it, as a raw image's holes extend.
    #[test]
    fn a_larger_declaration_grows_a_qcow2_image() {
        let d = temp("grow");
        let p = d.join("dasd0.img");
        let small = DiskGeometry { sectors: 0x800, sector_size: SECTOR_SIZE, header_bytes: HEADER_BYTES };
        let large = DiskGeometry { sectors: 0x10000, ..small };
        drop(DasdImage::open(&p, small, true).unwrap());
        let mut img = DasdImage::open(&p, large, true).unwrap();
        assert_eq!(img.len_bytes().unwrap(), large.sectors * SECTOR_SIZE as u64);
        img.write_at((large.sectors - 1) * SECTOR_SIZE as u64, &[1u8; SECTOR_SIZE]).unwrap();
        assert_eq!(img.qcow2().unwrap().check().unwrap(), vec![]);
        drop(img);
        let _ = fs::remove_dir_all(&d);
    }
}
