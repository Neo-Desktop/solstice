//! A qcow2 file read and written: the guest's bytes through the cluster map, every host
//! cluster's reference count, and the snapshot table.  The layout is
//! [`solstice_formats::qcow2`]'s; this is what does the I/O.
//!
//! **Blank clusters cost nothing.**  A write of zeros over a cluster that reads as zeros already
//! allocates nothing, and a cluster a write leaves all zeros is released: its entry made
//! unallocated (or the zero flag, where what lies below it -- the backing file -- is not zeros),
//! its host cluster's count dropped.  A released host cluster is the first a later allocation
//! takes, and the file is cut short when the clusters at its end are released.
//!
//! **Below.**  An unallocated cluster reads from what lies below the file: zeros for a DASD
//! image, the image an overlay is over ([`crate::cow`]).  Every read and write takes it as a
//! closure, `below(offset, buf)`, so the engine opens no other file; a partial write of an
//! unallocated cluster copies the rest of it from there.
//!
//! **Snapshots.**  [`Qcow2::snapshot_create`] saves the active L1 table in the snapshot table,
//! counting once more every L2 table and host cluster it reaches; a write to a cluster counted
//! more than once copies it first (and its L2 table, when that is shared).  [`Qcow2::apply`]
//! makes a snapshot's table the active one again, [`Qcow2::snapshot_delete`] drops one.  The
//! file stays one `qemu-img` reads, checks and lists the snapshots of.
//!
//! **Order.**  A count is raised on the file before anything refers to the cluster, and dropped
//! after the last reference is gone, so a process that dies between two writes leaves at worst
//! clusters counted more than they are used, never one in use that is counted short.  A COPIED
//! flag is cleared before a snapshot shares its cluster and set only after the sharing is gone,
//! so no shared cluster is ever flagged as its own; a process that dies while a snapshot is
//! made, applied or dropped may leave flags that disagree with the counts it leaked.  Nothing
//! is synced but by [`Qcow2::sync`]: like a raw image, durability past a host crash is not
//! claimed.
//!
//! **A host crash.**  That order is the order of the writes, which a process that dies keeps
//! and a host that crashes or loses power does not: of the writes made since the last sync,
//! any may have reached the disk and any not.  A table can then name a cluster whose count
//! never arrived, or a snapshot share one whose COPIED flag was never cleared, under a header
//! that says the image is whole (the dirty bit, set and cleared between two syncs, need never
//! have reached the disk either).  Written as it stands, such an image would give a cluster in
//! use out again, cut it off the end of the file, or write a snapshot's cluster in place.  So
//! the header is not taken at its word: an image opened to write has its counts and flags
//! checked against its tables first ([`Qcow2::counted_short`]), and one that counts a cluster
//! short, or flags a shared one as its own, is refused as a dirty one is, until a repair has
//! rebuilt its counts.  [`Qcow2::sync`], when it finds the bit set, puts the counts on the disk
//! before it clears the bit, and the cleared bit after.  What the guest wrote since the last
//! sync may still be lost, as on a raw image; what it wrote before is not written over.
//!
//! **The dirty bit.**  Every operation that changes the image's structure -- a guest write that
//! allocates, copies or releases a cluster, a snapshot made, applied or deleted, the guest grown
//! or reset, a table moved -- sets the header's dirty bit on the file before its first write of
//! a count, a table or the header, and clears it at its end, once its counts are written: two
//! writes of the header's feature bits for the operation, whatever it does.  A guest write into
//! a cluster of the image's own changes no table and writes no header.  So the file is marked
//! dirty only while an operation is under way, and a process stopped between two operations
//! leaves it clean.  One stopped in the middle of one, or an operation that failed part way
//! (which marks the handle unclean, and keeps the bit set from then on), leaves it dirty: it is
//! read as it is, but not opened to write until [`Qcow2::repair`] (or `qemu-img check -r all`)
//! has rebuilt its counts from its tables, released what they leaked and set its COPIED flags
//! right.  A writable open by QEMU repairs a dirty image itself, without a word; a plain
//! `qemu-img check` of one reports the leaks and the COPIED flags it finds as errors, though
//! nothing in use is counted short.
//!
//! **Compression.**  A compressed cluster is found when the image is opened and the image is
//! refused, naming the compression; [`Qcow2::inflate`] is where reading one would go, and a
//! write to one would inflate it into a new cluster as a write to a shared cluster copies it.

use std::collections::{BTreeSet, HashMap};
use std::fs::{File, OpenOptions};
use std::io::{self, ErrorKind, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use solstice_formats::qcow2::{self as fmt, at, Cluster, Compression, Header, Snapshot, OFFSET_MASK, OFLAG_COPIED};

/// What lies below the file: `below(guest offset, buf)` fills `buf` with what an unallocated
/// range reads as.
pub type Below<'a> = &'a mut dyn FnMut(u64, &mut [u8]) -> io::Result<()>;

/// How many clusters past the end of the file may still be counted: ones allocated and never
/// written, by a writer that stopped.  A count further on is damage.
const COUNTED_PAST_END: u64 = 1 << 20;

/// Zeros below: a DASD image's.
pub fn zeros(_off: u64, buf: &mut [u8]) -> io::Result<()> {
    buf.fill(0);
    Ok(())
}

fn invalid(path: &Path, why: impl std::fmt::Display) -> io::Error {
    io::Error::new(ErrorKind::InvalidData, format!("{}: {why}", path.display()))
}

fn unsupported(path: &Path, why: impl std::fmt::Display) -> io::Error {
    io::Error::new(ErrorKind::Unsupported, format!("{}: {why}", path.display()))
}

/// Whether the file at `path` begins with the qcow2 magic.
pub fn probe(path: &Path) -> io::Result<bool> {
    probe_file(&File::open(path)?)
}

/// Whether the open file `f` begins with the qcow2 magic.
pub fn probe_file(f: &File) -> io::Result<bool> {
    let mut magic = [0u8; 4];
    Ok(read_full(f, 0, &mut magic)? == 4 && fmt::is_qcow2(&magic))
}

/// One snapshot, as a listing gives it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SnapshotInfo {
    pub id: String,
    pub name: String,
    pub date_sec: u32,
    pub disk_size: u64,
}

/// An open qcow2 file.
#[derive(Debug)]
pub struct Qcow2 {
    path: PathBuf,
    file: File,
    /// The file was opened to read and write: it is opened once, and the path never again, so
    /// what is written is the file that was read.
    rw: bool,
    /// Writes are let through: every write checks this, so a handle whose file is open to write
    /// writes nothing until its refusals have passed.
    writable: bool,
    h: Header,
    cb: u32,
    cs: u64,
    backing: Option<String>,
    /// The active L1 table's entries; its room on the file in clusters.
    l1: Vec<u64>,
    l1_room: u64,
    /// L2 tables read so far, by host offset.
    l2: HashMap<u64, Vec<u64>>,
    /// Every host cluster's count, by cluster number, and the refcount table.
    refs: Vec<u16>,
    rt: Vec<u64>,
    /// Counts changed in memory and not yet written.
    dirty: BTreeSet<u64>,
    snapshots: Vec<Snapshot>,
    /// The clusters the snapshot table takes on the file.
    table_room: u64,
    /// No cluster below this one is free.
    free_hint: u64,
    /// The header's dirty bit is set on the file: set before the first change to what the
    /// counts and tables say, cleared at the next point where they are whole again.
    marked: AtomicBool,
    /// The image was found dirty, or a change failed part way since it was opened: the file may
    /// hold counts that nothing uses, and its dirty bit is left set.
    unclean: bool,
    /// The counts and COPIED flags were checked against the tables and found to cover them
    /// ([`Qcow2::counted_short`]), or were rebuilt from them: not checked again.
    covered: bool,
}

/// What a clean header does not vouch for ([`Qcow2::counted_short`]): the clusters counted
/// less than what refers to them, and the active tables' entries flagged COPIED whose cluster
/// something else uses too.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Short {
    pub short: u64,
    pub shared: u64,
}

impl Short {
    /// One clause: what was found.
    pub fn line(&self) -> String {
        format!(
            "{} cluster(s) in use counted short of what refers to them, {} shared cluster(s) flagged as the image's own",
            self.short, self.shared
        )
    }
}

/// What [`Qcow2::repair`] changed (or, in a dry run, would change).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Repair {
    /// The image was marked dirty.
    pub was_dirty: bool,
    /// Clusters counted more than their references call for (leaks), and less.
    pub over: u64,
    pub short: u64,
    /// Active table entries whose COPIED flag did not say what their count says.
    pub copied: u64,
    /// Refcount blocks whose cluster another of the image's structures (the guest's data, a
    /// table) uses too: each moved to a cluster of its own.
    pub moved: u64,
}

impl Repair {
    /// Whether the image was anything but whole.
    pub fn changed(&self) -> bool {
        self.was_dirty || self.over > 0 || self.short > 0 || self.copied > 0 || self.moved > 0
    }

    /// One line: what was found and done (or would be, `dry_run`).
    pub fn line(&self, dry_run: bool) -> String {
        if !self.changed() {
            return "its refcounts and COPIED flags are whole: nothing to repair".into();
        }
        let will = if dry_run { "would be " } else { "" };
        let mut line = format!(
            "{} cluster(s) counted more than used {will}released, {} counted short {will}raised, {} COPIED flag(s) {will}set right",
            self.over, self.short, self.copied
        );
        if self.moved > 0 {
            line = format!("{line}, {} refcount block(s) on a cluster other data uses {will}moved", self.moved);
        }
        if self.was_dirty {
            line = format!("marked dirty: {line}; the dirty bit {will}cleared");
        }
        line
    }
}

impl Qcow2 {
    /// A new, empty image at `path` (which must not exist) of `size` guest bytes in clusters of
    /// `1 << cluster_bits`, over the backing file `backing` when one is named.
    pub fn create(path: &Path, size: u64, cluster_bits: u32, backing: Option<&str>) -> io::Result<Qcow2> {
        if !fmt::CLUSTER_BITS_RANGE.contains(&cluster_bits) {
            return Err(io::Error::new(ErrorKind::InvalidInput, format!("a cluster of 2^{cluster_bits} bytes")));
        }
        let cs = 1u64 << cluster_bits;
        let name = backing.unwrap_or("").as_bytes();
        let h = Header::new(size, cluster_bits, name.len() as u32);
        if fmt::HEADER_LENGTH as u64 + 8 + name.len() as u64 > cs {
            return Err(io::Error::new(ErrorKind::InvalidInput, "the backing file's name does not fit the header cluster"));
        }
        let l1_clusters = fmt::div_ceil(u64::from(h.l1_size) * 8, cs).max(1);
        let total = 3 + l1_clusters;
        let mut file = OpenOptions::new().read(true).write(true).create_new(true).open(path)?;
        let _ = solstice_host::fs::make_sparse(&file);
        let mut c0 = h.encode();
        c0.extend_from_slice(&[0u8; 8]); // the end of the header extensions
        c0.extend_from_slice(name);
        file.write_all(&c0)?;
        file.seek(SeekFrom::Start(cs))?;
        file.write_all(&(2 * cs).to_be_bytes())?;
        file.seek(SeekFrom::Start(2 * cs))?;
        let counts: Vec<u8> = (0..total).flat_map(|_| 1u16.to_be_bytes()).collect();
        file.write_all(&counts)?;
        file.set_len(total * cs)?;
        file.sync_all()?;
        drop(file);
        Qcow2::open(path, true)
    }

    /// The image at `path`, to read (and to write when `writable`).  An image this engine cannot
    /// use is refused, saying why ([`Header::unsupported`], compressed clusters), and so is one
    /// marked dirty when it is opened to write: [`Qcow2::repair`] makes it whole first.  Read
    /// only, a dirty image is read as it is.  Every refusal is made before the handle lets a
    /// write through, so an image refused is never written.
    pub fn open(path: &Path, writable: bool) -> io::Result<Qcow2> {
        let mut q = Qcow2::load(path, writable)?;
        if writable {
            q.open_to_write()?;
        }
        Ok(q)
    }

    /// The image in `file`, opened from `path` to read (and to write too, when `rw`), read in for
    /// a caller with refusals of its own to make before it is written: the handle writes nothing
    /// until [`Qcow2::open_to_write`] (or [`Qcow2::repair_to_write`]) lets it, and the path is
    /// never opened again, so the file written is the one read and checked.
    pub fn open_file(path: &Path, file: File, rw: bool) -> io::Result<Qcow2> {
        Qcow2::load_file(path, file, rw)
    }

    /// This image, read in through a file opened to write ([`Qcow2::open_file`]), let write:
    /// refused, the file as it was, when it is marked dirty; then made ready to write (the
    /// autoclear bits it does not keep cleared).  When that fails the handle stays one to read,
    /// and nothing more is written to the file.
    pub fn open_to_write(&mut self) -> io::Result<()> {
        if self.writable {
            return Ok(());
        }
        self.can_write()?;
        if self.is_dirty() {
            return Err(io::Error::new(
                ErrorKind::InvalidData,
                format!(
                    "{}: this qcow2 image is marked dirty: it was left mid-update (a writer stopped while it wrote the image's tables, or a change to them failed part way), and its refcounts may count clusters nothing uses, or count some short; `qemu-img check -r all` repairs it",
                    self.path.display()
                ),
            ));
        }
        if let Some(s) = self.counted_short()? {
            return Err(io::Error::new(
                ErrorKind::InvalidData,
                format!(
                    "{}: this qcow2 image is not marked dirty, but its refcounts do not cover its tables ({}), as a host crash or a power loss leaves an image whose last writes did not all reach the disk; written as it is, a cluster in use could be given out again; `qemu-img check -r all` repairs it",
                    self.path.display(),
                    s.line()
                ),
            ));
        }
        self.writable = true;
        let r = self.settle();
        if r.is_err() {
            self.writable = false;
        }
        r
    }

    /// Whether the counts cover the tables, whatever the header says: `Some` when a cluster is
    /// counted less than what refers to it (written, it could be given out again, or cut off
    /// the end of the file), or an active entry is flagged COPIED whose cluster something else
    /// uses too (a write would go in place, into a snapshot).  A host crash leaves either under
    /// a clean header; a process that dies leaves neither.  Clusters counted more than they are
    /// used are leaks, and are not held against the image.  Reads the tables, writes nothing.
    pub fn counted_short(&mut self) -> io::Result<Option<Short>> {
        if self.covered {
            return Ok(None);
        }
        let want = self.called_for()?;
        let short = want.iter().filter(|(i, c)| self.refs.get(**i as usize).copied().unwrap_or(0) < **c).count() as u64;
        let shared = self.copied_wrong(&want)?.iter().filter(|(_, e, uses)| e & OFLAG_COPIED != 0 && *uses > 1).count() as u64;
        if short == 0 && shared == 0 {
            self.covered = true;
            return Ok(None);
        }
        Ok(Some(Short { short, shared }))
    }

    /// Refused when the file was opened to read only: it is never opened again to write.
    fn can_write(&self) -> io::Result<()> {
        if !self.rw {
            return Err(io::Error::new(ErrorKind::PermissionDenied, format!("{}: opened to read only", self.path.display())));
        }
        Ok(())
    }

    /// The image at `path` made whole, as `qemu-img check -r all` makes it: every count rebuilt
    /// from what refers to the cluster (the header, the refcount table and its blocks, the
    /// active and every snapshot's L1 and L2 tables, the snapshot table, the persistent bitmaps
    /// while they are valid), the clusters nothing uses released, the active tables' COPIED
    /// flags set by the counts, and the dirty bit cleared.  The image is read and checked first,
    /// to read only: a `dry_run`, or an image with nothing to repair, is left as it is (its
    /// persistent bitmaps kept), and says what would change.
    /// An image it must change is read in again through one file opened to write, and what
    /// that read finds is what is repaired.
    pub fn repair(path: &Path, dry_run: bool) -> io::Result<Repair> {
        let found = Qcow2::load(path, false)?.rebuild(false)?;
        if dry_run || !found.changed() {
            return Ok(found);
        }
        let mut q = Qcow2::load(path, true)?;
        let r = q.repair_to_write()?;
        q.sync()?;
        Ok(r)
    }

    /// This image, read in through a file opened to write ([`Qcow2::open_file`]), let write,
    /// rebuilt ([`Qcow2::rebuild`]) and made ready to write.  When that fails the handle stays
    /// one to read, its dirty bit left set.
    pub fn repair_to_write(&mut self) -> io::Result<Repair> {
        self.can_write()?;
        self.writable = true;
        let r = self.rebuild(true).and_then(|r| self.settle().map(|_| r));
        if r.is_err() {
            self.unclean = true;
            self.writable = false;
        }
        r
    }

    /// Whether the header's dirty bit is set: a writer stopped before its counts were whole.
    pub fn is_dirty(&self) -> bool {
        self.marked.load(Ordering::Relaxed)
    }

    /// The image at `path` read in, its file opened to read (and to write too, when `rw`), the
    /// handle letting no write through.
    fn load(path: &Path, rw: bool) -> io::Result<Qcow2> {
        Qcow2::load_file(path, OpenOptions::new().read(true).write(rw).open(path)?, rw)
    }

    fn load_file(path: &Path, file: File, rw: bool) -> io::Result<Qcow2> {
        let mut head = vec![0u8; 512];
        let n = read_full(&file, 0, &mut head)?;
        head.truncate(n);
        let h = Header::parse(&head).map_err(|e| invalid(path, e))?;
        if let Some(why) = h.unsupported() {
            return Err(unsupported(path, format!("this qcow2 image cannot be used: {why}")));
        }
        let (cb, cs) = (h.cluster_bits, h.cluster_size());
        let marked = h.incompatible_features & fmt::incompatible::DIRTY != 0;
        let mut q = Qcow2 {
            path: path.to_path_buf(),
            file,
            rw,
            writable: false,
            h,
            cb,
            cs,
            backing: None,
            l1: Vec::new(),
            l1_room: 0,
            l2: HashMap::new(),
            refs: Vec::new(),
            rt: Vec::new(),
            dirty: BTreeSet::new(),
            snapshots: Vec::new(),
            table_room: 0,
            free_hint: 1,
            marked: AtomicBool::new(marked),
            // an image found dirty is not known whole until it is rebuilt
            unclean: marked,
            covered: false,
        };
        q.h.incompatible_features &= !fmt::incompatible::DIRTY;
        if q.h.backing_file_offset != 0 {
            let mut name = vec![0u8; q.h.backing_file_size as usize];
            q.pread(q.h.backing_file_offset, &mut name)?;
            q.backing = Some(String::from_utf8(name).map_err(|_| invalid(path, "the backing file's name is not UTF-8"))?);
        }
        // the refcount table and its blocks
        // the refcount table and the active L1 table lie inside the file: past its end they
        // were never written, and would read as tables of nothing
        let end = fmt::div_ceil(q.file_len()?, cs) * cs;
        for (what, at, len) in [
            ("refcount table", q.h.refcount_table_offset, u64::from(q.h.refcount_table_clusters) * cs),
            ("active L1 table", q.h.l1_table_offset, u64::from(q.h.l1_size) * 8),
        ] {
            if len > 0 && at.saturating_add(len) > end {
                return Err(invalid(path, format!("its {what} ({len} bytes at {at:#x}) runs past the end of the file ({end:#x} bytes): the image is damaged")));
            }
        }
        let rt_bytes = q.pread_vec(q.h.refcount_table_offset, u64::from(q.h.refcount_table_clusters) * cs)?;
        q.rt = rt_bytes.chunks_exact(8).map(|c| u64::from_be_bytes(c.try_into().expect("8")) & OFFSET_MASK).collect();
        let per = q.per_block();
        // every refcount block has a cluster of its own, so a table naming more of them than the
        // file has clusters is damaged, and not worth the reading
        let named = q.rt.iter().filter(|o| **o != 0).count() as u64;
        if named > end / cs {
            return Err(invalid(path, format!("its refcount table names {named} refcount blocks in a file of {} clusters: the image is damaged", end / cs)));
        }
        for k in 0..q.rt.len() {
            let o = q.rt[k];
            if o == 0 {
                continue;
            }
            if o >= end {
                // never written there: its counts are not zeros, they are lost
                return Err(invalid(path, format!("its refcount table names the refcount block {o:#x}, past the end of the file ({end:#x} bytes): the image is damaged")));
            }
            if o % cs != 0 {
                // a block written there whole would run over the next cluster
                return Err(invalid(path, format!("its refcount table names the refcount block {o:#x}, not at the start of a cluster: the image is damaged; `qemu-img check -r all` rebuilds its refcount table")));
            }
            let block = q.pread_vec(o, cs)?;
            // the counts in memory reach as far as something is counted, not as far as the
            // table does: a table's last entry alone can stand for 2^40 clusters
            let Some(last) = block.chunks_exact(2).rposition(|c| c != [0, 0]) else { continue };
            let first = k as u64 * per;
            if first + last as u64 >= end / cs + COUNTED_PAST_END {
                return Err(invalid(path, format!("it counts the host cluster {:#x}, far past the end of the file ({end:#x} bytes): the image is damaged", (first + last as u64) * cs)));
            }
            if q.refs.len() < (first + per) as usize {
                q.refs.resize((first + per) as usize, 0);
            }
            for (i, c) in block.chunks_exact(2).enumerate() {
                q.refs[first as usize + i] = u16::from_be_bytes([c[0], c[1]]);
            }
        }
        q.l1 = q.load_l1(q.h.l1_table_offset, q.h.l1_size)?;
        q.l1_room = fmt::div_ceil(u64::from(q.h.l1_size) * 8, cs);
        if q.h.nb_snapshots > 0 {
            // the table's length is not in the header: read until every entry is whole, and
            // never past the end of the file, which is the table cut short
            let mut len = cs;
            loop {
                let mut bytes = vec![0u8; len as usize];
                let had = read_full(&q.file, q.h.snapshots_offset, &mut bytes)?;
                bytes.truncate(had);
                match Snapshot::parse_table(&bytes, q.h.nb_snapshots, q.h.size) {
                    Ok((t, on_file)) => {
                        q.table_room = fmt::div_ceil(on_file as u64, cs);
                        q.snapshots = t;
                        break;
                    }
                    Err(e) if had as u64 == len && len < fmt::MAX_SNAPSHOT_TABLE_BYTES && e.0.ends_with("cut short") => len *= 2,
                    Err(e) => return Err(invalid(path, e)),
                }
            }
        }
        q.check_snapshots(end)?;
        q.scan_tables()?;
        q.free_hint = 1;
        Ok(q)
    }

    /// Every snapshot's L1 table inside the file (`end`, its length in whole clusters), as the
    /// active one must be, all of them together too, each being a table of its own; and its
    /// guest no larger than an L1 table can cover, since [`Qcow2::apply`] makes that size the
    /// image's.  A table shorter than its guest needs is let be: one taken before the image grew,
    /// by a writer that left no size of its own, reads as unallocated past its end.
    fn check_snapshots(&self, end: u64) -> io::Result<()> {
        let mut total = 0u64;
        for s in &self.snapshots {
            let len = u64::from(s.l1_size) * 8;
            total += len;
            if s.l1_table_offset.saturating_add(len) > end || total > end {
                return Err(invalid(
                    &self.path,
                    format!("the snapshot {}'s L1 table ({len} bytes at {:#x}) runs past the end of the file ({end:#x} bytes): the image is damaged", s.id, s.l1_table_offset),
                ));
            }
            if fmt::l1_entries(s.disk_size, self.cb) > fmt::MAX_L1_BYTES / 8 {
                return Err(invalid(&self.path, format!("the snapshot {} is of a disk of {:#x} bytes, more than an L1 table covers: the image is damaged", s.id, s.disk_size)));
            }
        }
        Ok(())
    }

    /// A writable image made ready to write: the autoclear bits whose meaning this engine does
    /// not keep (persistent bitmaps) cleared, as the format asks of a writer that does not
    /// maintain them, and the bitmaps' clusters released, which nothing reads once the bit is
    /// clear; then the counts flushed and the dirty bit cleared again.
    fn settle(&mut self) -> io::Result<()> {
        if self.h.autoclear_features != 0 {
            let bitmaps = self.h.autoclear_features & fmt::autoclear::BITMAPS != 0;
            self.pwrite(at::AUTOCLEAR_FEATURES, &0u64.to_be_bytes())?;
            self.h.autoclear_features = 0;
            if bitmaps {
                self.release_bitmaps()?;
            }
        }
        self.clean_point()
    }

    /// The host clusters the persistent bitmaps the header extension names take, while the
    /// autoclear bit says they are valid: the directory, each bitmap's table and the clusters
    /// the tables hold.  A bitmap that does not parse, or lies past the end of the file, names none.
    fn bitmap_clusters(&self) -> io::Result<Vec<u64>> {
        let mut out = Vec::new();
        if self.h.autoclear_features & fmt::autoclear::BITMAPS == 0 {
            return Ok(out);
        }
        let c0 = self.pread_vec(0, self.cs)?;
        let Some(ext) = fmt::bitmaps_extension(&c0, self.h.header_length) else { return Ok(out) };
        let cs = self.cs;
        let end = fmt::div_ceil(self.file_len()?, cs) * cs;
        if ext.directory_offset % cs != 0 || ext.directory_size > 64 << 20 || ext.directory_offset == 0 || ext.directory_offset.saturating_add(ext.directory_size) > end {
            return Ok(out);
        }
        let dir = self.pread_vec(ext.directory_offset, ext.directory_size)?;
        let Ok(tables) = fmt::bitmap_tables(&dir, ext.nb_bitmaps) else { return Ok(out) };
        // each table is one of its own inside the file, so together they are no longer than it
        let mut total = 0u64;
        for (off, n) in tables {
            let len = u64::from(n) * 8;
            if off == 0 || off % cs != 0 || len > fmt::MAX_L1_BYTES || off.saturating_add(len) > end || total + len > end {
                continue;
            }
            total += len;
            let table = self.pread_vec(off, u64::from(n) * 8)?;
            out.extend(table.chunks_exact(8).map(|c| u64::from_be_bytes(c.try_into().expect("8")) & OFFSET_MASK).filter(|e| *e != 0 && *e < end));
            out.extend((0..fmt::div_ceil(len, cs)).map(|i| off + i * cs));
        }
        out.extend((0..fmt::div_ceil(ext.directory_size, cs)).map(|i| ext.directory_offset + i * cs));
        Ok(out)
    }

    /// The clusters of the persistent bitmaps released (read while the autoclear bit was still
    /// set in memory).  A cluster counted nothing already is left as it is.
    fn release_bitmaps(&mut self) -> io::Result<()> {
        let was = self.h.autoclear_features;
        self.h.autoclear_features |= fmt::autoclear::BITMAPS;
        let clusters = self.bitmap_clusters();
        self.h.autoclear_features = was;
        for c in clusters? {
            if self.count(c) > 0 {
                self.decref(c)?;
            }
        }
        self.flush_counts()
    }

    /// The active table and every snapshot's read through: a compressed cluster refuses the
    /// image, and so does an entry that names a host cluster past the end of the file (an L2
    /// table, or a guest cluster's), which nothing could have written there, or one not at the
    /// start of a cluster (a snapshot's L1 table, an L2 table, a guest cluster stored whole),
    /// which a write there would run over the next.
    fn scan_tables(&mut self) -> io::Result<()> {
        let cs = self.cs;
        let path = self.path.clone();
        let unaligned = |what: &str, off: u64| invalid(&path, format!("its tables name {what} at {off:#x}, not at the start of a cluster: the image is damaged"));
        for s in &self.snapshots {
            if s.l1_size > 0 && s.l1_table_offset % cs != 0 {
                return Err(unaligned(&format!("the snapshot {}'s L1 table", s.id), s.l1_table_offset));
            }
        }
        let end = fmt::div_ceil(self.file_len()?, self.cs) * self.cs;
        let mut past: Option<u64> = None;
        let mut note = |off: u64| {
            if off >= end && past.is_none() {
                past = Some(off);
            }
            off >= end
        };
        let mut found = 0u64;
        // one L1 table in memory at a time: an image may keep thousands of snapshots
        let snapshots: Vec<(u64, u32)> = self.snapshots.iter().map(|s| (s.l1_table_offset, s.l1_size)).collect();
        for snapshot in std::iter::once(None).chain(snapshots.into_iter().map(Some)) {
            let l1 = match snapshot {
                None => self.l1.clone(),
                Some((off, n)) => self.load_l1(off, n)?,
            };
            if let Some(e) = l1.iter().map(|e| e & OFFSET_MASK).find(|o| o % cs != 0) {
                return Err(unaligned("an L2 table", e));
            }
            for e in l1.iter().map(|e| e & OFFSET_MASK).filter(|o| *o != 0) {
                if note(e) {
                    continue;
                }
                let cb = self.cb;
                for x in self.table(e)?.clone() {
                    let c = Cluster::decode(x, cb);
                    found += u64::from(matches!(c, Cluster::Compressed { .. }));
                    if let Some(h) = c.host().filter(|h| h % cs != 0) {
                        return Err(invalid(&self.path, format!("its tables name a guest cluster at {h:#x}, not at the start of a cluster: the image is damaged")));
                    }
                    for h in c.host_clusters(cb) {
                        note(h);
                    }
                }
            }
        }
        if let Some(off) = past {
            return Err(invalid(&self.path, format!("its tables name the host cluster {off:#x}, past the end of the file ({end:#x} bytes): the image is damaged")));
        }
        if found > 0 {
            return Err(unsupported(
                &self.path,
                format!(
                    "{found} compressed cluster(s) ({}): compressed qcow2 images are not supported yet; `qemu-img convert -O qcow2` writes it uncompressed",
                    self.h.compression.name()
                ),
            ));
        }
        Ok(())
    }

    // -- the file ------------------------------------------------------------------------------

    fn pread(&self, off: u64, buf: &mut [u8]) -> io::Result<()> {
        read_full(&self.file, off, buf).map(|_| ())
    }

    fn pread_vec(&self, off: u64, len: u64) -> io::Result<Vec<u8>> {
        let mut v = vec![0u8; len as usize];
        self.pread(off, &mut v)?;
        Ok(v)
    }

    /// A write of the image's structure (a count, a table, the header): the dirty bit set on
    /// the file first.
    fn pwrite(&self, off: u64, data: &[u8]) -> io::Result<()> {
        self.mark_dirty()?;
        self.pwrite_data(off, data)
    }

    /// A write of guest bytes into a cluster of the image's own, which no table change goes
    /// with.
    fn pwrite_data(&self, off: u64, data: &[u8]) -> io::Result<()> {
        if !self.writable {
            return Err(io::Error::new(ErrorKind::PermissionDenied, format!("{}: opened to read only", self.path.display())));
        }
        fault()?;
        #[cfg(test)]
        if off == at::INCOMPATIBLE_FEATURES {
            BIT_WRITES.with(|c| c.set(c.get() + 1));
            ORDER.with(|o| o.borrow_mut().push(if data[7] & 1 != 0 { "set" } else { "clear" }));
        } else {
            ORDER.with(|o| o.borrow_mut().push("write"));
        }
        let mut f = &self.file;
        f.seek(SeekFrom::Start(off))?;
        f.write_all(data)
    }

    /// The header's dirty bit set on the file, when it is not.
    fn mark_dirty(&self) -> io::Result<()> {
        if !self.is_dirty() {
            let f = self.h.incompatible_features | fmt::incompatible::DIRTY;
            self.pwrite_data(at::INCOMPATIBLE_FEATURES, &f.to_be_bytes())?;
            self.marked.store(true, Ordering::Relaxed);
        }
        Ok(())
    }

    /// Every count flushed, and the dirty bit cleared when nothing has failed part way since the
    /// image was opened.
    fn clean_point(&mut self) -> io::Result<()> {
        if let Err(e) = self.flush_counts() {
            self.unclean = true;
            return Err(e);
        }
        if self.is_dirty() && !self.unclean {
            self.clear_dirty()?;
        }
        Ok(())
    }

    /// The header's dirty bit cleared on the file.
    fn clear_dirty(&self) -> io::Result<()> {
        self.pwrite_data(at::INCOMPATIBLE_FEATURES, &self.h.incompatible_features.to_be_bytes())?;
        self.marked.store(false, Ordering::Relaxed);
        Ok(())
    }

    /// `r` passed on, the operation that gave it over.  One that failed once the dirty bit was
    /// set, or with counts changed in memory that the file does not have yet, marks the image
    /// unclean, the bit kept for a repair (the counts, when they are written, may count what
    /// nothing uses); one refused before it changed anything does not.  One that succeeded ends at a clean point: its counts are flushed
    /// (each operation flushes its own), and the dirty bit is cleared, so that the bit is set on
    /// the file only while an operation is under way.  A clear that fails leaves the bit set,
    /// which asks for no more than a check, and the next clean point clears it.
    fn finish<T>(&mut self, r: io::Result<T>) -> io::Result<T> {
        match r {
            Err(e) => {
                if self.is_dirty() || !self.dirty.is_empty() {
                    self.unclean = true;
                }
                Err(e)
            }
            Ok(v) => {
                if self.is_dirty() && !self.unclean {
                    if let Err(e) = self.flush_counts() {
                        self.unclean = true;
                        return Err(e);
                    }
                    let _ = self.clear_dirty();
                }
                Ok(v)
            }
        }
    }

    fn load_l1(&self, off: u64, n: u32) -> io::Result<Vec<u64>> {
        if n == 0 {
            return Ok(Vec::new());
        }
        let b = self.pread_vec(off, u64::from(n) * 8)?;
        Ok(b.chunks_exact(8).map(|c| u64::from_be_bytes(c.try_into().expect("8"))).collect())
    }

    /// The L2 table at host offset `off`.
    fn table(&mut self, off: u64) -> io::Result<&Vec<u64>> {
        if !self.l2.contains_key(&off) {
            let b = self.pread_vec(off, self.cs)?;
            let t = b.chunks_exact(8).map(|c| u64::from_be_bytes(c.try_into().expect("8"))).collect();
            self.l2.insert(off, t);
        }
        Ok(&self.l2[&off])
    }

    /// The L2 table at host offset `off` made `table`: on the file, then in memory, so a write
    /// that fails leaves the two alike.
    fn put_table(&mut self, off: u64, table: Vec<u64>) -> io::Result<()> {
        let bytes: Vec<u8> = table.iter().flat_map(|e| e.to_be_bytes()).collect();
        self.pwrite(off, &bytes)?;
        self.l2.insert(off, table);
        Ok(())
    }

    /// Entry `i` of the active L1 table made `e`, on the file and then in memory.
    fn put_l1_entry(&mut self, i: usize, e: u64) -> io::Result<()> {
        self.pwrite(self.h.l1_table_offset + i as u64 * 8, &e.to_be_bytes())?;
        self.l1[i] = e;
        Ok(())
    }

    // -- what the image is ---------------------------------------------------------------------

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The guest's size in bytes.
    pub fn size(&self) -> u64 {
        self.h.size
    }

    pub fn cluster_size(&self) -> u64 {
        self.cs
    }

    /// The backing file the header names.
    pub fn backing(&self) -> Option<&str> {
        self.backing.as_deref()
    }

    pub fn compression(&self) -> Compression {
        self.h.compression
    }

    /// The host file's length.
    pub fn file_len(&self) -> io::Result<u64> {
        Ok(self.file.metadata()?.len())
    }

    pub fn file(&self) -> &File {
        &self.file
    }

    pub fn snapshots(&self) -> Vec<SnapshotInfo> {
        self.snapshots
            .iter()
            .map(|s| SnapshotInfo { id: s.id.clone(), name: s.name.clone(), date_sec: s.date_sec, disk_size: s.disk_size })
            .collect()
    }

    /// The snapshot whose id or name is `which` (an id first).
    pub fn find(&self, which: &str) -> Option<SnapshotInfo> {
        let s = self.snapshots.iter().find(|s| s.id == which).or_else(|| self.snapshots.iter().find(|s| s.name == which))?;
        Some(SnapshotInfo { id: s.id.clone(), name: s.name.clone(), date_sec: s.date_sec, disk_size: s.disk_size })
    }

    fn snapshot_index(&self, which: &str) -> io::Result<usize> {
        self.snapshots
            .iter()
            .position(|s| s.id == which)
            .or_else(|| self.snapshots.iter().position(|s| s.name == which))
            .ok_or_else(|| io::Error::new(ErrorKind::NotFound, format!("{}: no snapshot {which}", self.path.display())))
    }

    /// What one guest cluster is in the table `l1`.
    fn entry_in(&mut self, l1: &[u64], ci: u64) -> io::Result<Cluster> {
        let n = self.cs / 8;
        let Some(e) = l1.get((ci / n) as usize) else { return Ok(Cluster::Unallocated) };
        let t = e & OFFSET_MASK;
        if t == 0 {
            return Ok(Cluster::Unallocated);
        }
        let cb = self.cb;
        Ok(Cluster::decode(self.table(t)?[(ci % n) as usize], cb))
    }

    fn view(&self, snapshot: Option<&str>) -> io::Result<(Vec<u64>, u64)> {
        match snapshot {
            None => Ok((self.l1.clone(), self.h.size)),
            Some(w) => {
                let s = &self.snapshots[self.snapshot_index(w)?];
                Ok((self.load_l1(s.l1_table_offset, s.l1_size)?, s.disk_size))
            }
        }
    }

    /// The guest byte ranges, in order and merged, that the active table (or snapshot `which`'s)
    /// holds: stored or reading as zeros, not falling through to what lies below.  With `data`
    /// only the stored ones.
    pub fn held_ranges(&mut self, which: Option<&str>, data: bool) -> io::Result<Vec<(u64, u64)>> {
        let (l1, size) = self.view(which)?;
        let n = self.cs / 8;
        let mut out: Vec<(u64, u64)> = Vec::new();
        for (i, e) in l1.iter().enumerate() {
            let t = e & OFFSET_MASK;
            if t == 0 {
                continue;
            }
            let table = self.table(t)?.clone();
            for (j, x) in table.iter().enumerate() {
                let held = match Cluster::decode(*x, self.cb) {
                    Cluster::Unallocated => false,
                    Cluster::Zero { .. } => !data,
                    Cluster::Data { .. } | Cluster::Compressed { .. } => true,
                };
                if !held {
                    continue;
                }
                let start = (i as u64 * n + j as u64) * self.cs;
                if start >= size {
                    break;
                }
                let end = (start + self.cs).min(size);
                match out.last_mut() {
                    Some(last) if last.1 == start => last.1 = end,
                    _ => out.push((start, end)),
                }
            }
        }
        Ok(out)
    }

    /// Guest bytes the active table holds that no snapshot shares (written since it was last
    /// made a snapshot's, or applied from one): its stored clusters counted once, and its zero
    /// clusters in tables of its own.
    pub fn own_bytes(&mut self) -> io::Result<u64> {
        let mut n = 0;
        for t in self.l1.clone().iter().map(|e| e & OFFSET_MASK).filter(|t| *t != 0) {
            let own_table = self.count(t) == 1;
            for e in self.table(t)?.clone() {
                n += match Cluster::decode(e, self.cb) {
                    Cluster::Data { offset } if self.count(offset) == 1 => self.cs,
                    Cluster::Zero { .. } if own_table => self.cs,
                    _ => 0,
                };
            }
        }
        Ok(n)
    }

    /// Bytes of stored clusters the snapshots hold that the active table does not: what the
    /// snapshot table pins in the file beyond the disk as it stands.
    pub fn pinned_bytes(&mut self) -> io::Result<u64> {
        let stored = |me: &mut Qcow2, l1: &[u64], into: &mut std::collections::HashSet<u64>| -> io::Result<()> {
            for t in l1.iter().map(|e| e & OFFSET_MASK).filter(|t| *t != 0) {
                for e in me.table(t)?.clone() {
                    if let Cluster::Data { offset } = Cluster::decode(e, me.cb) {
                        into.insert(offset);
                    }
                }
            }
            Ok(())
        };
        let mut active = std::collections::HashSet::new();
        let l1 = self.l1.clone();
        stored(self, &l1, &mut active)?;
        let mut pinned = std::collections::HashSet::new();
        for s in self.snapshots.clone() {
            let l1 = self.load_l1(s.l1_table_offset, s.l1_size)?;
            stored(self, &l1, &mut pinned)?;
        }
        Ok(pinned.difference(&active).count() as u64 * self.cs)
    }

    /// Bytes of stored clusters the snapshots `which` (ids or names) hold that neither the
    /// active table nor any other snapshot does: what deleting them all releases.
    pub fn pinned_by(&mut self, which: &[String]) -> io::Result<u64> {
        let stored = |me: &mut Qcow2, l1: &[u64], into: &mut std::collections::HashSet<u64>| -> io::Result<()> {
            for t in l1.iter().map(|e| e & OFFSET_MASK).filter(|t| *t != 0) {
                for e in me.table(t)?.clone() {
                    if let Cluster::Data { offset } = Cluster::decode(e, me.cb) {
                        into.insert(offset);
                    }
                }
            }
            Ok(())
        };
        let mut gone = Vec::new();
        for w in which {
            gone.push(self.snapshot_index(w)?);
        }
        let (mut leaving, mut staying) = (std::collections::HashSet::new(), std::collections::HashSet::new());
        let l1 = self.l1.clone();
        stored(self, &l1, &mut staying)?;
        for (i, s) in self.snapshots.clone().into_iter().enumerate() {
            let l1 = self.load_l1(s.l1_table_offset, s.l1_size)?;
            stored(self, &l1, if gone.contains(&i) { &mut leaving } else { &mut staying })?;
        }
        Ok(leaving.difference(&staying).count() as u64 * self.cs)
    }

    /// Host clusters the active table's guest clusters hold data in.
    pub fn data_clusters(&mut self) -> io::Result<u64> {
        Ok(self.held_ranges(None, true)?.iter().map(|(a, b)| fmt::div_ceil(b - a, self.cs)).sum())
    }

    // -- reading -------------------------------------------------------------------------------

    /// Fill `buf` from guest offset `off` of the active table.
    pub fn read(&mut self, off: u64, buf: &mut [u8], below: Below) -> io::Result<()> {
        let l1 = std::mem::take(&mut self.l1);
        let r = self.read_in(&l1, self.h.size, off, buf, below);
        self.l1 = l1;
        r
    }

    /// Fill `buf` from guest offset `off` as snapshot `which` saved it.
    pub fn read_snapshot(&mut self, which: &str, off: u64, buf: &mut [u8], below: Below) -> io::Result<()> {
        let (l1, size) = self.view(Some(which))?;
        self.read_in(&l1, size, off, buf, below)
    }

    fn read_in(&mut self, l1: &[u64], size: u64, off: u64, buf: &mut [u8], below: Below) -> io::Result<()> {
        let mut done = 0usize;
        while done < buf.len() {
            let vo = off + done as u64;
            let in_c = vo % self.cs;
            let n = ((self.cs - in_c) as usize).min(buf.len() - done);
            let piece = &mut buf[done..done + n];
            if vo >= size {
                piece.fill(0);
            } else {
                match self.entry_in(l1, vo / self.cs)? {
                    Cluster::Unallocated => below(vo, piece)?,
                    Cluster::Zero { .. } => piece.fill(0),
                    Cluster::Data { offset } => self.pread(offset + in_c, piece)?,
                    c @ Cluster::Compressed { .. } => {
                        let whole = self.inflate(c)?;
                        piece.copy_from_slice(&whole[in_c as usize..in_c as usize + n]);
                    }
                }
            }
            done += n;
        }
        Ok(())
    }

    /// A compressed cluster's bytes, whole: where decompression goes.  Not supported yet (an
    /// image holding one is refused when it is opened), so this names the compression.
    fn inflate(&self, c: Cluster) -> io::Result<Vec<u8>> {
        let Cluster::Compressed { offset, len } = c else { unreachable!("inflate takes a compressed cluster") };
        Err(unsupported(
            &self.path,
            format!("a compressed cluster at {offset:#x} ({len} bytes, {}): compressed qcow2 images are not supported yet", self.h.compression.name()),
        ))
    }

    // -- counts --------------------------------------------------------------------------------

    fn per_block(&self) -> u64 {
        self.cs / 2
    }

    fn count(&self, off: u64) -> u16 {
        self.refs.get((off / self.cs) as usize).copied().unwrap_or(0)
    }

    /// Whether refcount block `k` is on the file.
    fn has_block(&self, k: u64) -> bool {
        self.rt.get(k as usize).is_some_and(|o| *o != 0)
    }

    /// Cluster `idx` counted `v` times.  When its refcount block cannot be made the count is
    /// left as it was.
    fn set_count(&mut self, idx: u64, v: u16) -> io::Result<()> {
        let per = self.per_block();
        self.within_reach(idx)?;
        if idx as usize >= self.refs.len() {
            self.refs.resize(((idx / per + 1) * per) as usize, 0);
        }
        let was = self.refs[idx as usize];
        self.refs[idx as usize] = v;
        self.dirty.insert(idx);
        if let Err(e) = self.ensure_block(idx / per) {
            self.refs[idx as usize] = was;
            self.dirty.insert(idx);
            return Err(e);
        }
        Ok(())
    }

    /// Refused when cluster `idx` is past what the largest refcount table counts.
    fn within_reach(&self, idx: u64) -> io::Result<()> {
        if idx >= fmt::MAX_REFCOUNT_TABLE_BYTES / 8 * self.per_block() {
            return Err(unsupported(&self.path, format!("host cluster {:#x} is past what the largest refcount table counts", idx * self.cs)));
        }
        Ok(())
    }

    /// Refcount block `k` on the file, made (and its table entry written) when it is not; the
    /// refcount table grown first when it has no entry `k`.  The new block's own count is on the
    /// file before the table names the block, and the entry is set in memory only once the block
    /// and the entry are on the file: a table written meanwhile (a move, while the new block's
    /// count is placed) never names a block that is not there.  When the block cannot be made
    /// nothing in memory refers to it.
    fn ensure_block(&mut self, k: u64) -> io::Result<()> {
        if self.has_block(k) {
            return Ok(());
        }
        if k as usize >= self.rt.len() {
            self.grow_refcount_table(k)?;
            if self.has_block(k) {
                return Ok(());
            }
        }
        let c = self.find_free(1);
        let per = self.per_block();
        if c as usize >= self.refs.len() {
            self.refs.resize(((c / per + 1) * per) as usize, 0);
        }
        self.refs[c as usize] = 1;
        self.dirty.insert(c);
        let made = (|| {
            if c / per != k {
                // the block that counts the new block, and that count on the file: a block
                // already there (the new one in a hole it covers) has it only in memory so far
                self.ensure_block(c / per)?;
                self.write_count(c)?;
                if self.has_block(k) {
                    // made while the table moved under the block that counts this one
                    return Ok(false);
                }
            }
            // the block whole, then the table entry that points at it
            self.write_block_at(k, c * self.cs)?;
            self.pwrite(self.h.refcount_table_offset + k * 8, &(c * self.cs).to_be_bytes())?;
            Ok(true)
        })();
        match made {
            Ok(true) => {
                self.rt[k as usize] = c * self.cs;
                Ok(())
            }
            Ok(false) => {
                // the cluster taken for nothing: counted that nothing uses until it is flushed
                self.refs[c as usize] = 0;
                self.dirty.insert(c);
                self.free_hint = self.free_hint.min(c);
                Ok(())
            }
            Err(e) => {
                self.refs[c as usize] = 0;
                self.dirty.insert(c);
                Err(e)
            }
        }
    }

    /// The refcount table moved to a larger one with an entry `k`.  The new table and the
    /// refcount blocks that count it are placed past every counted cluster, the blocks and the
    /// table written before the header names them (its offset and length in one write), and the
    /// old table released after: a process that stops part way leaves the old table in use, or
    /// the new one and the old one's clusters counted that nothing uses.
    fn grow_refcount_table(&mut self, k: u64) -> io::Result<()> {
        let (cs, per) = (self.cs, self.per_block());
        let from = self.refs.iter().rposition(|c| *c != 0).map_or(1, |i| i as u64 + 1);
        // the new table's clusters and the new blocks', until both cover themselves: the table
        // at least twice the old one, so that it is seldom moved, but never past the largest
        // table the format's readers accept when a smaller one is enough
        let (mut tab, mut blocks) = (0u64, 0u64);
        let doubled = (self.rt.len() as u64 * 2).min(fmt::MAX_REFCOUNT_TABLE_BYTES / 8);
        let missing = loop {
            let end = from + blocks + tab;
            let entries = (k + 1).max(fmt::div_ceil(end, per)).max(doubled);
            let t = fmt::div_ceil(entries * 8, cs);
            let missing: Vec<u64> = (from / per..fmt::div_ceil(end, per)).filter(|b| !self.has_block(*b)).collect();
            if t <= tab && missing.len() as u64 <= blocks {
                break missing;
            }
            tab = tab.max(t);
            blocks = blocks.max(missing.len() as u64);
        };
        let table_bytes = tab * cs;
        if table_bytes > fmt::MAX_REFCOUNT_TABLE_BYTES {
            return Err(unsupported(&self.path, format!("the image has outgrown the largest refcount table ({} bytes)", fmt::MAX_REFCOUNT_TABLE_BYTES)));
        }
        let end = from + missing.len() as u64 + tab;
        let at = from + missing.len() as u64;
        let (old_rt, old_at, old_clusters) = (self.rt.clone(), self.h.refcount_table_offset, self.h.refcount_table_clusters);
        if end as usize > self.refs.len() {
            self.refs.resize(((end - 1) / per + 1) as usize * per as usize, 0);
        }
        self.rt.resize((table_bytes / 8) as usize, 0);
        for (j, b) in missing.iter().enumerate() {
            self.rt[*b as usize] = (from + j as u64) * cs;
        }
        for i in from..end {
            self.refs[i as usize] = 1;
            self.dirty.insert(i);
        }
        let moved = (|| {
            for b in from / per..=(end - 1) / per {
                self.write_block(b)?;
            }
            let bytes: Vec<u8> = self.rt.iter().flat_map(|o| o.to_be_bytes()).collect();
            self.pwrite(at * cs, &bytes)?;
            let mut f = Vec::new();
            f.extend_from_slice(&(at * cs).to_be_bytes());
            f.extend_from_slice(&(tab as u32).to_be_bytes());
            self.pwrite(at::REFCOUNT_TABLE_OFFSET, &f)
        })();
        if let Err(e) = moved {
            self.rt = old_rt;
            for i in from..end {
                self.refs[i as usize] = 0;
                self.dirty.insert(i);
            }
            return Err(e);
        }
        self.h.refcount_table_offset = at * cs;
        self.h.refcount_table_clusters = tab as u32;
        for i in 0..u64::from(old_clusters) {
            self.decref(old_at + i * cs)?;
        }
        Ok(())
    }

    fn write_block(&mut self, k: u64) -> io::Result<()> {
        self.write_block_at(k, self.rt[k as usize])
    }

    /// Refcount block `k`'s counts written whole at host offset `at`.
    fn write_block_at(&mut self, k: u64, at: u64) -> io::Result<()> {
        let per = self.per_block() as usize;
        let from = k as usize * per;
        let bytes: Vec<u8> = (from..from + per).flat_map(|i| self.refs.get(i).copied().unwrap_or(0).to_be_bytes()).collect();
        self.pwrite(at, &bytes)?;
        self.dirty.retain(|i| i / per as u64 != k);
        Ok(())
    }

    /// Cluster `idx`'s count written to the refcount block that covers it, which is on the file.
    fn write_count(&mut self, idx: u64) -> io::Result<()> {
        let per = self.per_block();
        let at = self.rt[(idx / per) as usize] + (idx % per) * 2;
        self.pwrite(at, &self.refs[idx as usize].to_be_bytes())?;
        self.dirty.remove(&idx);
        Ok(())
    }

    /// Every changed count written to the file.  A count of a cluster no refcount block covers
    /// is written by making the block, unless it is zero, which a missing block already says.
    fn flush_counts(&mut self) -> io::Result<()> {
        let per = self.per_block();
        let mut by_block: std::collections::BTreeMap<u64, Vec<u64>> = std::collections::BTreeMap::new();
        for i in &self.dirty {
            by_block.entry(i / per).or_default().push(*i);
        }
        for (k, idx) in by_block {
            if !self.has_block(k) {
                if idx.iter().all(|i| self.refs.get(*i as usize).copied().unwrap_or(0) == 0) {
                    for i in idx {
                        self.dirty.remove(&i);
                    }
                } else {
                    self.ensure_block(k)?;
                }
            } else if idx.len() > 64 {
                self.write_block(k)?;
            } else {
                for i in idx {
                    self.write_count(i)?;
                }
            }
        }
        self.trim()
    }

    /// The file cut short past its last counted cluster; never while the image is unclean, when
    /// the counts may miss clusters in use.
    fn trim(&mut self) -> io::Result<()> {
        if self.unclean {
            return Ok(());
        }
        let last = self.refs.iter().rposition(|c| *c != 0).map_or(1, |i| i as u64 + 1);
        if self.file_len()? > last * self.cs {
            self.mark_dirty()?;
                fault()?;
            self.file.set_len(last * self.cs)?;
        }
        Ok(())
    }

    /// The first run of `n` free clusters.
    fn find_free(&self, n: u64) -> u64 {
        let mut start = self.free_hint.max(1);
        loop {
            let run = (start..start + n).find(|i| self.refs.get(*i as usize).is_some_and(|c| *c != 0));
            match run {
                None => return start,
                Some(busy) => start = busy + 1,
            }
        }
    }

    /// `n` contiguous clusters counted once; their host offset.  The counts are written before
    /// this returns, so the caller may refer to them at once.
    fn alloc(&mut self, n: u64) -> io::Result<u64> {
        let start = self.find_free(n);
        let (per, top) = (self.per_block(), start + n);
        self.within_reach(top - 1)?;
        if top as usize > self.refs.len() {
            self.refs.resize((((top - 1) / per + 1) * per) as usize, 0);
        }
        // all of them counted before a refcount block is made, so it is never one of them
        for i in start..top {
            self.refs[i as usize] = 1;
            self.dirty.insert(i);
        }
        for k in start / per..=(top - 1) / per {
            if let Err(e) = self.ensure_block(k) {
                for i in start..top {
                    self.refs[i as usize] = 0;
                    self.dirty.insert(i);
                }
                return Err(e);
            }
        }
        if n == 1 {
            self.free_hint = start + 1;
        }
        self.flush_counts()?;
        Ok(start * self.cs)
    }

    fn incref(&mut self, off: u64) -> io::Result<()> {
        let idx = off / self.cs;
        let c = self.count(off);
        if c == u16::MAX {
            return Err(unsupported(&self.path, format!("cluster {off:#x} is counted {c} times already")));
        }
        self.set_count(idx, c + 1)
    }

    /// One reference to the host cluster at `off` dropped; at none it is free.
    fn decref(&mut self, off: u64) -> io::Result<()> {
        let idx = off / self.cs;
        let c = self.count(off);
        if c == 0 {
            return Err(invalid(&self.path, format!("cluster {off:#x} is released, but nothing counts it")));
        }
        self.set_count(idx, c - 1)?;
        if c == 1 {
            self.l2.remove(&off);
            self.free_hint = self.free_hint.min(idx);
        }
        Ok(())
    }

    // -- writing -------------------------------------------------------------------------------

    /// Write `data` at guest offset `off` of the active table.
    pub fn write(&mut self, off: u64, data: &[u8], below: Below) -> io::Result<()> {
        if off + data.len() as u64 > self.h.size {
            return Err(io::Error::new(ErrorKind::InvalidInput, format!("{}: a write at {off:#x}+{:#x} is past the image's {:#x} bytes", self.path.display(), data.len(), self.h.size)));
        }
        let r = self.write_inner(off, data, below);
        self.finish(r)
    }

    fn write_inner(&mut self, off: u64, data: &[u8], below: Below) -> io::Result<()> {
        let mut done = 0usize;
        while done < data.len() {
            let vo = off + done as u64;
            let in_c = vo % self.cs;
            let n = ((self.cs - in_c) as usize).min(data.len() - done);
            self.write_piece(vo / self.cs, in_c as usize, &data[done..done + n], below)?;
            done += n;
        }
        Ok(())
    }

    /// `len` bytes at `off` made to read as zeros.
    pub fn write_zeroes(&mut self, off: u64, len: u64, below: Below) -> io::Result<()> {
        let r = self.write_zeroes_inner(off, len, below);
        self.finish(r)
    }

    fn write_zeroes_inner(&mut self, off: u64, len: u64, below: Below) -> io::Result<()> {
        let end = (off + len).min(self.h.size);
        let mut vo = off;
        let zeros = vec![0u8; self.cs as usize];
        while vo < end {
            let in_c = vo % self.cs;
            let n = (self.cs - in_c).min(end - vo) as usize;
            self.write_piece(vo / self.cs, in_c as usize, &zeros[..n], below)?;
            vo += n as u64;
        }
        Ok(())
    }

    /// The guest bytes of cluster `ci` that lie inside the image.
    fn cluster_len(&self, ci: u64) -> usize {
        (self.h.size - ci * self.cs).min(self.cs) as usize
    }

    /// Cluster `ci` as it reads now, whole.
    fn content(&mut self, ci: u64, cur: Cluster, below: Below) -> io::Result<Vec<u8>> {
        let mut buf = vec![0u8; self.cluster_len(ci)];
        match cur {
            Cluster::Unallocated => below(ci * self.cs, &mut buf)?,
            Cluster::Zero { .. } => {}
            Cluster::Data { offset } => self.pread(offset, &mut buf)?,
            c @ Cluster::Compressed { .. } => buf = self.inflate(c)?,
        }
        Ok(buf)
    }

    fn write_piece(&mut self, ci: u64, in_c: usize, piece: &[u8], below: Below) -> io::Result<()> {
        let l1 = std::mem::take(&mut self.l1);
        let cur = self.entry_in(&l1, ci);
        self.l1 = l1;
        let cur = cur?;
        let blank = solstice_host::simd::is_zero(piece);
        let whole = in_c == 0 && piece.len() == self.cluster_len(ci);
        if let Cluster::Data { offset } = cur {
            if self.count(offset) == 1 && !blank {
                return self.pwrite_data(offset + in_c as u64, piece);
            }
        }
        if blank {
            match cur {
                Cluster::Zero { .. } => return Ok(()),
                Cluster::Unallocated => {
                    let mut was = vec![0u8; piece.len()];
                    below(ci * self.cs + in_c as u64, &mut was)?;
                    if solstice_host::simd::is_zero(&was) {
                        return Ok(());
                    }
                }
                _ => {}
            }
        }
        let mut buf = if whole { vec![0u8; piece.len()] } else { self.content(ci, cur, below)? };
        buf[in_c..in_c + piece.len()].copy_from_slice(piece);
        if solstice_host::simd::is_zero(&buf) {
            return self.place(ci, cur, None, below);
        }
        if let Cluster::Data { offset } = cur {
            if self.count(offset) == 1 {
                return self.pwrite_data(offset + in_c as u64, piece);
            }
        }
        self.place(ci, cur, Some(buf), below)
    }

    /// Guest cluster `ci`, which is `old`, made `content` in a new host cluster, or blank
    /// (`None`): unallocated where what lies below reads as zeros, the zero flag where not.
    fn place(&mut self, ci: u64, old: Cluster, content: Option<Vec<u8>>, below: Below) -> io::Result<()> {
        let new = match content {
            Some(mut buf) => {
                let off = self.alloc(1)?;
                buf.resize(self.cs as usize, 0);
                self.pwrite_data(off, &buf)?;
                Cluster::Data { offset: off }
            }
            None => {
                let mut b = vec![0u8; self.cluster_len(ci)];
                below(ci * self.cs, &mut b)?;
                if b.iter().all(|x| *x == 0) { Cluster::Unallocated } else { Cluster::Zero { offset: 0 } }
            }
        };
        self.set_entry(ci, new)?;
        for h in old.host_clusters(self.cb) {
            self.decref(h)?;
        }
        self.flush_counts()
    }

    /// The active table's entry for guest cluster `ci` set to `c`: its L2 table made, or copied
    /// when a snapshot shares it.
    fn set_entry(&mut self, ci: u64, c: Cluster) -> io::Result<()> {
        let n = self.cs / 8;
        let (l1i, l2i) = ((ci / n) as usize, (ci % n) as usize);
        let mut t = self.l1[l1i] & OFFSET_MASK;
        if t == 0 {
            if c == Cluster::Unallocated {
                return Ok(());
            }
            t = self.alloc(1)?;
            self.put_table(t, vec![0; n as usize])?;
            self.put_l1_entry(l1i, t | OFLAG_COPIED)?;
        } else if self.count(t) > 1 {
            let copy = self.table(t)?.clone();
            let new = self.alloc(1)?;
            self.put_table(new, copy)?;
            self.put_l1_entry(l1i, new | OFLAG_COPIED)?;
            self.decref(t)?;
            t = new;
        } else {
            self.table(t)?;
        }
        let copied = c.host().is_some_and(|h| self.count(h) == 1);
        let e = c.encode(copied, self.cb);
        let table = &self.l2[&t];
        if e == 0 && table.iter().enumerate().all(|(i, x)| i == l2i || *x == 0) {
            // a table of nothing but unallocated clusters is no table: released with them
            self.put_l1_entry(l1i, 0)?;
            return self.decref(t);
        }
        self.pwrite(t + l2i as u64 * 8, &e.to_be_bytes())?;
        self.l2.get_mut(&t).expect("loaded")[l2i] = e;
        Ok(())
    }

    // -- the whole table -----------------------------------------------------------------------

    /// One reference more (`up`) or less to every L2 table `l1` reaches and every host cluster
    /// their entries hold.
    fn count_tree(&mut self, l1: &[u64], up: bool) -> io::Result<()> {
        for t in l1.iter().map(|e| e & OFFSET_MASK).filter(|t| *t != 0) {
            let table = self.table(t)?.clone();
            for e in table {
                for h in Cluster::decode(e, self.cb).host_clusters(self.cb) {
                    if up { self.incref(h)? } else { self.decref(h)? }
                }
            }
            if up { self.incref(t)? } else { self.decref(t)? }
        }
        Ok(())
    }

    /// The COPIED flags of the active tables made to say what the counts say: set on an entry
    /// whose cluster is counted once, clear on one a snapshot shares.
    fn fix_copied(&mut self) -> io::Result<()> {
        let mut l1 = self.l1.clone();
        for l1e in l1.iter_mut() {
            let t = *l1e & OFFSET_MASK;
            if t == 0 {
                continue;
            }
            let mut table = self.table(t)?.clone();
            let mut changed = false;
            for e in table.iter_mut() {
                let c = Cluster::decode(*e, self.cb);
                let want = c.encode(c.host().is_some_and(|h| self.count(h) == 1), self.cb);
                if want != *e {
                    *e = want;
                    changed = true;
                }
            }
            if changed {
                self.put_table(t, table)?;
            }
            *l1e = t | if self.count(t) == 1 { OFLAG_COPIED } else { 0 };
        }
        if l1 != self.l1 {
            let bytes: Vec<u8> = l1.iter().flat_map(|e| e.to_be_bytes()).collect();
            self.pwrite(self.h.l1_table_offset, &bytes)?;
            self.l1 = l1;
        }
        Ok(())
    }

    /// The active L1 table replaced by `l1` for a guest of `size` bytes: moved to new clusters
    /// when it outgrows its room, the header's size and L1 fields written.  A shorter table is
    /// padded with unallocated entries to the length the header gives, never shortened: the
    /// header's length is what a reader counts the table's clusters by.
    fn set_l1(&mut self, mut l1: Vec<u64>, size: u64) -> io::Result<()> {
        let need = (fmt::l1_entries(size, self.cb) as usize).max(self.h.l1_size as usize);
        if l1.len() < need {
            l1.resize(need, 0);
        }
        let clusters = fmt::div_ceil(l1.len() as u64 * 8, self.cs).max(1);
        let bytes: Vec<u8> = l1.iter().flat_map(|e| e.to_be_bytes()).collect();
        let len = l1.len() as u32;
        if clusters > self.l1_room {
            let off = self.alloc(clusters)?;
            self.pwrite(off, &bytes)?;
            let mut f = Vec::new();
            f.extend_from_slice(&len.to_be_bytes());
            f.extend_from_slice(&off.to_be_bytes());
            self.pwrite(at::L1_SIZE, &f)?;
            let old = (self.h.l1_table_offset, self.l1_room);
            (self.h.l1_table_offset, self.h.l1_size, self.l1_room, self.l1) = (off, len, clusters, l1);
            for i in 0..old.1 {
                self.decref(old.0 + i * self.cs)?;
            }
        } else {
            // written in place: memory follows each write that lands, so that a later one
            // failing leaves the two alike
            self.pwrite(self.h.l1_table_offset, &bytes)?;
            self.l1 = l1;
            if len != self.h.l1_size {
                self.pwrite(at::L1_SIZE, &len.to_be_bytes())?;
                self.h.l1_size = len;
            }
        }
        self.pwrite(at::SIZE, &size.to_be_bytes())?;
        self.h.size = size;
        self.flush_counts()
    }

    /// The guest grown to `size` bytes (never shrunk: a smaller size is left as it is).
    pub fn grow(&mut self, size: u64) -> io::Result<()> {
        let r = self.grow_inner(size);
        self.finish(r)
    }

    fn grow_inner(&mut self, size: u64) -> io::Result<()> {
        if size <= self.h.size {
            return Ok(());
        }
        let l1 = self.l1.clone();
        self.set_l1(l1, size)
    }

    /// Every write of the active table discarded: the guest `size` bytes of what lies below.
    /// The snapshots stay.
    pub fn reset(&mut self, size: u64) -> io::Result<()> {
        let r = self.reset_inner(size);
        self.finish(r)
    }

    fn reset_inner(&mut self, size: u64) -> io::Result<()> {
        let old = std::mem::take(&mut self.l1);
        let empty = vec![0u64; fmt::l1_entries(size, self.cb) as usize];
        self.l1 = old.clone();
        self.set_l1(empty, size)?;
        self.count_tree(&old, false)?;
        self.flush_counts()
    }

    // -- snapshots -----------------------------------------------------------------------------

    /// The snapshot table written anew as `table`, the header pointed at it, the old table
    /// released.  `table` is the one in memory only once the header names it on the file.
    fn write_snapshot_table(&mut self, table: Vec<Snapshot>) -> io::Result<()> {
        let bytes = fmt::encode_table(&table);
        if bytes.len() as u64 > fmt::MAX_SNAPSHOT_TABLE_BYTES {
            return Err(unsupported(&self.path, format!("a snapshot table of {} bytes (the format's readers accept {})", bytes.len(), fmt::MAX_SNAPSHOT_TABLE_BYTES)));
        }
        let old = (self.h.snapshots_offset, self.table_room);
        let (off, room) = if bytes.is_empty() {
            (0, 0)
        } else {
            let n = fmt::div_ceil(bytes.len() as u64, self.cs);
            let off = self.alloc(n)?;
            self.pwrite(off, &bytes)?;
            (off, n)
        };
        let mut f = Vec::new();
        f.extend_from_slice(&(table.len() as u32).to_be_bytes());
        f.extend_from_slice(&off.to_be_bytes());
        if let Err(e) = self.pwrite(at::NB_SNAPSHOTS, &f) {
            // the new table's clusters, which nothing names, released
            for i in 0..room {
                let _ = self.decref(off + i * self.cs);
            }
            return Err(e);
        }
        self.h.nb_snapshots = table.len() as u32;
        self.snapshots = table;
        self.h.snapshots_offset = off;
        self.table_room = room;
        for i in 0..old.1 {
            self.decref(old.0 + i * self.cs)?;
        }
        self.flush_counts()
    }

    /// A snapshot of the active table named `name`; its id.
    pub fn snapshot_create(&mut self, name: &str) -> io::Result<String> {
        self.snapshot_create_as(name, None)
    }

    /// [`Qcow2::snapshot_create`] with the id `id` when one is given (no snapshot may have it),
    /// else the next above every id the table holds.
    pub fn snapshot_create_as(&mut self, name: &str, id: Option<&str>) -> io::Result<String> {
        let r = self.snapshot_create_inner(name, id);
        self.finish(r)
    }

    fn snapshot_create_inner(&mut self, name: &str, id: Option<&str>) -> io::Result<String> {
        if let Some(id) = id.filter(|id| self.snapshots.iter().any(|s| s.id == *id)) {
            return Err(io::Error::new(ErrorKind::AlreadyExists, format!("{}: a snapshot has the id {id} already", self.path.display())));
        }
        if self.snapshots.len() as u32 >= fmt::MAX_SNAPSHOTS {
            return Err(unsupported(&self.path, format!("the image has {} snapshots, as many as the format allows", self.snapshots.len())));
        }
        if name.len() > usize::from(u16::MAX) {
            return Err(io::Error::new(ErrorKind::InvalidInput, format!("{}: a snapshot name of {} bytes (the format allows {})", self.path.display(), name.len(), u16::MAX)));
        }
        if self.snapshots.iter().any(|s| s.name == name) {
            return Err(io::Error::new(ErrorKind::AlreadyExists, format!("{}: a snapshot is named {name} already", self.path.display())));
        }
        let l1 = self.l1.clone();
        self.count_tree(&l1, true)?;
        self.flush_counts()?;
        self.fix_copied()?;
        let n = fmt::div_ceil(self.l1.len() as u64 * 8, self.cs).max(1);
        let off = self.alloc(n)?;
        let bytes: Vec<u8> = self.l1.iter().map(|e| e & !OFLAG_COPIED).flat_map(|e| e.to_be_bytes()).collect();
        self.pwrite(off, &bytes)?;
        let id = id.map_or_else(|| (self.snapshots.iter().filter_map(|s| s.id.parse::<u64>().ok()).max().unwrap_or(0) + 1).to_string(), str::to_string);
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
        let mut table = self.snapshots.clone();
        let old_table = self.h.snapshots_offset;
        table.push(Snapshot {
            l1_table_offset: off,
            l1_size: self.l1.len() as u32,
            id: id.clone(),
            name: name.to_string(),
            date_sec: now.as_secs() as u32,
            date_nsec: now.subsec_nanos(),
            vm_clock_nsec: 0,
            vm_state_size: 0,
            disk_size: self.h.size,
            extra_rest: Vec::new(),
        });
        if let Err(e) = self.write_snapshot_table(table) {
            if self.h.snapshots_offset != old_table {
                // the header names the new table: the snapshot is made, on the file and in
                // memory, and what failed after (the old table's release) left at worst leaks
                self.unclean = true;
                return Err(e);
            }
            // what the snapshot would have held, released again: nothing on the file names it
            for k in 0..n {
                let _ = self.decref(off + k * self.cs);
            }
            let _ = self.count_tree(&l1, false).and_then(|_| self.flush_counts()).and_then(|_| self.fix_copied());
            return Err(e);
        }
        Ok(id)
    }

    /// The active table made snapshot `which`'s (its id or name): every write since discarded.
    pub fn apply(&mut self, which: &str) -> io::Result<()> {
        let r = self.apply_inner(which);
        self.finish(r)
    }

    fn apply_inner(&mut self, which: &str) -> io::Result<()> {
        let s = self.snapshots[self.snapshot_index(which)?].clone();
        let snap = self.load_l1(s.l1_table_offset, s.l1_size)?;
        self.count_tree(&snap, true)?;
        self.flush_counts()?;
        let old = self.l1.clone();
        self.set_l1(snap, s.disk_size)?;
        self.count_tree(&old, false)?;
        self.flush_counts()?;
        self.fix_copied()
    }

    /// Snapshot `which` (its id or name) dropped, and the clusters only it held released.
    pub fn snapshot_delete(&mut self, which: &str) -> io::Result<()> {
        let r = self.snapshot_delete_inner(which);
        self.finish(r)
    }

    fn snapshot_delete_inner(&mut self, which: &str) -> io::Result<()> {
        let i = self.snapshot_index(which)?;
        let mut table = self.snapshots.clone();
        let s = table.remove(i);
        let snap = self.load_l1(s.l1_table_offset, s.l1_size)?;
        self.write_snapshot_table(table)?;
        self.count_tree(&snap, false)?;
        for k in 0..fmt::div_ceil(u64::from(s.l1_size) * 8, self.cs).max(1) {
            self.decref(s.l1_table_offset + k * self.cs)?;
        }
        self.flush_counts()?;
        self.fix_copied()
    }

    /// Snapshot `which` (its id or name) written as a new image at `dst` (which must not
    /// exist): the guest it saved, its stored clusters copied, nothing else -- the new image has
    /// no snapshot and no backing file.  Returns the bytes copied.
    pub fn export(&mut self, which: &str, dst: &Path) -> io::Result<u64> {
        let (_, size) = self.view(Some(which))?;
        let ranges = self.held_ranges(Some(which), true)?;
        let mut out = Qcow2::create(dst, size, fmt::CLUSTER_BITS, None)?;
        let mut buf = vec![0u8; 1 << 20];
        let mut copied = 0;
        for (start, end) in ranges {
            let mut at = start;
            while at < end {
                let n = ((end - at) as usize).min(buf.len());
                self.read_snapshot(which, at, &mut buf[..n], &mut zeros)?;
                out.write(at, &buf[..n], &mut zeros)?;
                at += n as u64;
                copied += n as u64;
            }
        }
        out.sync()?;
        Ok(copied)
    }

    /// Every count written and the dirty bit cleared when the image is whole: a clean point
    /// without a sync, before the file is left as it stands for a while (read only under an
    /// overlay).
    pub fn flush(&mut self) -> io::Result<()> {
        if !self.writable {
            return Ok(());
        }
        self.clean_point()
    }

    /// Everything written on the host's disk.  When the dirty bit is set and may be cleared,
    /// the counts are on the disk before it is: a host that crashes during the sync leaves the
    /// image marked dirty or whole, never marked whole over counts that did not arrive.
    pub fn sync(&mut self) -> io::Result<()> {
        if !self.writable {
            return Ok(());
        }
        if self.is_dirty() && !self.unclean {
            if let Err(e) = self.flush_counts() {
                self.unclean = true;
                return Err(e);
            }
            self.sync_file()?;
            self.clear_dirty()?;
        } else {
            self.clean_point()?;
        }
        self.sync_file()
    }

    fn sync_file(&self) -> io::Result<()> {
        #[cfg(test)]
        ORDER.with(|o| o.borrow_mut().push("sync"));
        self.file.sync_data()
    }

    /// The count every host cluster's references call for, by cluster number: what a check
    /// counts the file's structures by.
    fn called_for(&mut self) -> io::Result<HashMap<u64, u16>> {
        let mut want: HashMap<u64, u16> = HashMap::new();
        let cs = self.cs;
        let mut add = |off: u64, n: u64| {
            for i in 0..n {
                let c = want.entry((off / cs) + i).or_default();
                *c = c.saturating_add(1);
            }
        };
        add(0, 1);
        for b in self.bitmap_clusters()? {
            add(b, 1);
        }
        add(self.h.refcount_table_offset, u64::from(self.h.refcount_table_clusters));
        for b in self.rt.iter().filter(|b| **b != 0) {
            add(*b, 1);
        }
        // the active L1 table's clusters as a reader counts them: by the header's length
        add(self.h.l1_table_offset, fmt::div_ceil(u64::from(self.h.l1_size) * 8, cs).max(1));
        add(self.h.snapshots_offset, self.table_room);
        let snapshots: Vec<(u64, u32)> = self.snapshots.iter().map(|s| (s.l1_table_offset, s.l1_size)).collect();
        for snapshot in std::iter::once(None).chain(snapshots.into_iter().map(Some)) {
            let l1 = match snapshot {
                None => self.l1.clone(),
                Some((off, n)) => {
                    add(off, fmt::div_ceil(u64::from(n) * 8, cs).max(1));
                    self.load_l1(off, n)?
                }
            };
            for t in l1.iter().map(|e| e & OFFSET_MASK).filter(|t| *t != 0) {
                add(t, 1);
                for e in self.table(t)?.clone() {
                    for h in Cluster::decode(e, self.cb).host_clusters(self.cb) {
                        add(h, 1);
                    }
                }
            }
        }
        Ok(want)
    }

    /// Every count made what the image's structures call for ([`Qcow2::called_for`]) and, with
    /// `apply`, written: each refcount block on the file whole (one on a cluster another structure
    /// uses moved to one of its own; a refcount table on one is refused), a block made for counts none
    /// covers, the file cut short past its last counted cluster, the active tables' COPIED flags
    /// set by the counts, and the dirty bit cleared.  Says what differed.
    fn rebuild(&mut self, apply: bool) -> io::Result<Repair> {
        let mut want = self.called_for()?;
        let cs = self.cs;
        // the refcount table written over what else uses its clusters would lose that: refused
        for i in 0..u64::from(self.h.refcount_table_clusters) {
            let at = self.h.refcount_table_offset + i * cs;
            if want.get(&(at / cs)).copied().unwrap_or(0) > 1 {
                return Err(invalid(
                    &self.path,
                    format!("the refcount table's cluster {at:#x} is used by another of the image's structures too: the image is damaged past this repair; `qemu-img check -r all` rebuilds its refcount table elsewhere"),
                ));
            }
        }
        // a refcount block whose cluster something else uses too (the guest's data, a table,
        // another block) is moved to a cluster of its own, never written over the other
        let mut moved = Vec::new();
        for (k, &b) in self.rt.iter().enumerate() {
            if b == 0 {
                continue;
            }
            let c = want.entry(b / cs).or_default();
            if *c > 1 {
                *c -= 1;
                moved.push(k as u64);
            }
        }
        let top = self.refs.len().max(want.keys().max().map_or(0, |m| *m as usize + 1));
        let mut r = Repair { was_dirty: self.is_dirty(), moved: moved.len() as u64, ..Repair::default() };
        for i in 0..top as u64 {
            let (has, should) = (self.refs.get(i as usize).copied().unwrap_or(0), want.get(&i).copied().unwrap_or(0));
            if has > should {
                r.over += 1;
            } else if has < should {
                r.short += 1;
            }
        }
        r.copied = self.check_copied()?.len() as u64;
        if !apply {
            return Ok(r);
        }
        if let Some(m) = want.keys().max() {
            self.within_reach(*m)?;
        }
        let per = self.per_block() as usize;
        let mut refs = vec![0u16; fmt::div_ceil(top as u64, per as u64) as usize * per];
        for (i, c) in &want {
            refs[*i as usize] = *c;
        }
        // the counts are now what the tables call for: trusted, to trim the file by
        self.refs = refs;
        self.unclean = false;
        self.covered = true;
        self.dirty.clear();
        self.free_hint = 1;
        for k in &moved {
            self.rt[*k as usize] = 0;
        }
        self.mark_dirty()?;
        for k in 0..self.rt.len() as u64 {
            if self.has_block(k) {
                self.write_block(k)?;
            }
        }
        // counts no block covers: their blocks made, which counts them too
        for k in 0..(self.refs.len() / per) as u64 {
            if !self.has_block(k) && self.refs[k as usize * per..(k as usize + 1) * per].iter().any(|c| *c != 0) {
                self.ensure_block(k)?;
            }
        }
        // a moved block made again where it counts anything; the table's entry cleared where not
        for k in &moved {
            if !self.has_block(*k) {
                self.pwrite(self.h.refcount_table_offset + k * 8, &0u64.to_be_bytes())?;
            }
        }
        self.flush_counts()?;
        self.fix_copied()?;
        self.clean_point()?;
        Ok(r)
    }

    /// The counts the file's structures call for, checked against the counts it keeps: the
    /// clusters counted wrong, by host offset (what it keeps, what is called for).  A test's
    /// check, as `qemu-img check` is the operator's.
    pub fn check(&mut self) -> io::Result<Vec<(u64, u16, u16)>> {
        let want = self.called_for()?;
        let top = self.refs.len().max(want.keys().max().map_or(0, |m| *m as usize + 1));
        let mut wrong = Vec::new();
        for i in 0..top as u64 {
            let (has, should) = (self.refs.get(i as usize).copied().unwrap_or(0), want.get(&i).copied().unwrap_or(0));
            if has != should {
                wrong.push((i * self.cs, has, should));
            }
        }
        Ok(wrong)
    }

    /// The entries of the active L1 and L2 tables whose COPIED flag does not say what their
    /// references say (set exactly when the cluster is used once), by where the entry is on the
    /// file, what it holds and the count its cluster's references call for.  A test's check:
    /// `qemu-img check` reports these against the counts kept, and repairs them once its
    /// `-r leaks` has made the counts what the references call for.
    pub fn check_copied(&mut self) -> io::Result<Vec<(u64, u64, u16)>> {
        let want = self.called_for()?;
        self.copied_wrong(&want)
    }

    /// [`Qcow2::check_copied`] by counts already called for.
    fn copied_wrong(&mut self, want: &HashMap<u64, u16>) -> io::Result<Vec<(u64, u64, u16)>> {
        let cb = self.cb;
        let uses = |off: u64| want.get(&(off >> cb)).copied().unwrap_or(0);
        let mut wrong = Vec::new();
        for (i, e) in self.l1.clone().into_iter().enumerate() {
            let t = e & OFFSET_MASK;
            if t == 0 {
                continue;
            }
            if (uses(t) == 1) != (e & OFLAG_COPIED != 0) {
                wrong.push((self.h.l1_table_offset + i as u64 * 8, e, uses(t)));
            }
            for (j, x) in self.table(t)?.clone().into_iter().enumerate() {
                if let Some(h) = Cluster::decode(x, cb).host() {
                    if (uses(h) == 1) != (x & OFLAG_COPIED != 0) {
                        wrong.push((t + j as u64 * 8, x, uses(h)));
                    }
                }
            }
        }
        Ok(wrong)
    }
}

impl Drop for Qcow2 {
    /// A writable image's last counts written, and its dirty bit cleared when nothing failed part
    /// way: an image closed is whole.  Nothing is synced.
    fn drop(&mut self) {
        if self.writable {
            let _ = self.clean_point();
        }
    }
}

#[cfg(test)]
thread_local! {
    /// The writes a test lets through before the next one fails as a crash would stop it.
    pub(crate) static FAULT: std::cell::Cell<Option<u64>> = const { std::cell::Cell::new(None) };
    /// The write [`FAULT`] fails is the only one: the writes after it land, as after a
    /// transient failure.
    pub(crate) static FAULT_ONCE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(test)]
thread_local! {
    /// The writes of the header's feature bits (the dirty bit set or cleared) made so far.
    static BIT_WRITES: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    /// The file's writes and syncs in the order they were made: `set` and `clear` of the dirty
    /// bit, `write` of anything else, `sync`.
    static ORDER: std::cell::RefCell<Vec<&'static str>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Where a write to the file fails when a test asks it to: [`FAULT`] counts down to it, and
/// every write from there fails, or only that one with [`FAULT_ONCE`].
#[cfg(test)]
fn fault() -> io::Result<()> {
    FAULT.with(|f| match f.get() {
        Some(0) => {
            if FAULT_ONCE.with(|o| o.replace(false)) {
                f.set(None);
            }
            Err(io::Error::new(ErrorKind::Other, "a write failed on purpose"))
        }
        Some(n) => {
            f.set(Some(n - 1));
            Ok(())
        }
        None => Ok(()),
    })
}

#[cfg(not(test))]
#[inline(always)]
fn fault() -> io::Result<()> {
    Ok(())
}

/// Fill `buf` from `off` of `file`, zeros past its end; the bytes the file had.
fn read_full(file: &File, off: u64, buf: &mut [u8]) -> io::Result<usize> {
    let mut f = file;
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
    Ok(got)
}

#[cfg(test)]
#[path = "qcow2_tests.rs"]
mod tests;
