//! The installed load source: the system's two copies on the DASD, read the way an A or B IPL
//! places them, and the check of a placed copy against its own description.
//!
//! An installed load source keeps its objects in segments laid out by a static directory (the
//! image profile's `[image.load_source]`): a header page carrying the directory's eyecatcher and
//! version, and a table page, both carrying records, each an extent -- a run of a segment's
//! address space kept on contiguous pages: where in the segment it starts, its length, and its
//! base page.  A segment may be kept as several extents.  An address in an extent is on page
//! base + the page bias + (its distance from the extent's start >> 12); an address in no extent
//! is not on the load source.  The disk is 520-byte sectors, eight to a 4096-byte page, each
//! sector carrying an 8-byte header before its 512 data bytes.  The header names the address of
//! the page the sector keeps: the directory's two pages are pages naming its addresses, wherever
//! on the disk they are, and of the directories a disk keeps (one may be for older code) the
//! static directory is the one placing the LID directory.
//!
//! Where each copy of each object is kept the load source's own LID directory says (itself kept
//! at an address the static directory places): the A copy under the object's id, the B copy
//! under the id with the B bit set, each as a segment, an offset in it, a length and the copy's
//! first sector on the disk -- which must be where the static directory puts that address, or
//! the copy is refused.  Nothing about the segments is declared: a copy is placed from wherever
//! the directory keeps it.  The copy's vector object (its LID: the vector's id, with the B bit
//! for the B copy) carries the load table, which names every other object, its size and its real
//! address; each is read from the LID of its id (with the same B bit).  An object the directory
//! keeps under neither id (the bss reservation) is zeros of the size the load table records.
//! The directory's objects are keyed by their A copy's location, `(segment << 24) | offset`,
//! whichever copy is placed, and by their real address when the directory keeps no A copy.  The
//! function-name tables are built from the placed side's copies, each keyed by where that side
//! keeps it: the placed objects, and the side's copy of any object the load table does not place
//! that holds a descriptor a placed object's traceback record points at.
//!
//! [`LoadSourceDirectory`] is the object directory an A or B IPL places from.
//!
//! A placed copy carries the description its link step wrote of it (`[image.self_description]`):
//! a nucleus block inside the vector object and service blocks (inside the vector object, the
//! service object, or both), each found by its eyecatcher.  A block's header names the copy's
//! side (A or B, in the nucleus block) and the segments its objects are kept in; its entries map
//! storage, each naming a segment too.  [`check_description`] holds the placed objects to it.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use solstice_devices::dasd::Store;
use solstice_formats::ebcdic;

use crate::medium::{Copies, MediumError, Obj, ObjectDirectory, ReadAt};
use crate::profile::{self, Profile};

pub const SECTOR: usize = 520;
pub const SECTOR_HEADER: usize = 8;
pub const SECTORS_PER_PAGE: usize = 8;
/// One 4096-byte page as eight raw sectors.
pub const PAGE: usize = SECTOR * SECTORS_PER_PAGE;

/// Which copy of an object: the A side's or the B side's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    A,
    B,
}

impl Side {
    pub fn letter(self) -> &'static str {
        match self {
            Side::A => "A",
            Side::B => "B",
        }
    }

    /// "a" or "b", in either case and with white space about it.
    pub fn parse(text: &str) -> Result<Side, MediumError> {
        match text.trim().to_lowercase().as_str() {
            "a" => Ok(Side::A),
            "b" => Ok(Side::B),
            _ => refuse(format!("the side is 'a' or 'b', not {text:?}")),
        }
    }
}

fn refuse<T>(message: String) -> Result<T, MediumError> {
    Err(MediumError::not_on_the_load_source(message))
}

fn not_its_own<T>(message: String) -> Result<T, MediumError> {
    Err(MediumError::not_its_own_copy(message))
}

fn io_error(path: &Path, e: std::io::Error) -> MediumError {
    MediumError::not_on_the_load_source(format!("{}: {e}", path.display()))
}

/// What the image profile says of the installed load source.
struct Layout {
    static_directory: u64,
    directory_table: u64,
    /// Pages from a directory's header page to its table page.
    table_pages: u64,
    sector_address: usize,
    header_records: usize,
    page_bias: u64,
    eyecatcher: Vec<u8>,
    static_eyecatcher_at: usize,
    static_version: usize,
    static_version_length: usize,
    record_length: usize,
    extent_id: usize,
    extent_base_page: usize,
    extent_size_code: usize,
    extent_size_shift: u64,
    extent_size_bias: u64,
    lid_directory: u64,
    lid_directory_eyecatcher: Vec<u8>,
    lid_eyecatcher_at: usize,
    lid_header_length: usize,
    lid_record_length: usize,
    lid_count_mask: u64,
    lid_size_units: usize,
    lid_unit: u64,
    lid_location: usize,
    lid_first_sector: usize,
    b_copy_lid_bit: u64,
}

fn encoded(text: &str, key: &str) -> Result<Vec<u8>, MediumError> {
    ebcdic::cp037_encode(text)
        .map_err(|c| MediumError::not_on_the_load_source(format!("the role table's {key} {text:?} has {c:?}")))
}

fn layout(profile: &Profile) -> Result<Layout, MediumError> {
    let ls = profile.layout("load_source")?;
    let (static_directory, directory_table) = (ls.int("static_directory")?, ls.int("directory_table")?);
    let pages = directory_table.checked_sub(static_directory).filter(|d| *d > 0 && (static_directory | directory_table) & 0xFFF == 0);
    let Some(span) = pages else {
        return refuse(format!(
            "the role table's directory_table {directory_table:#x} is not a page address past static_directory {static_directory:#x}"
        ));
    };
    Ok(Layout {
        static_directory,
        directory_table,
        table_pages: span >> 12,
        sector_address: ls.int("sector_address")? as usize,
        header_records: ls.int("header_records")? as usize,
        page_bias: ls.int("page_bias")?,
        eyecatcher: encoded(ls.text("eyecatcher")?, "eyecatcher")?,
        static_eyecatcher_at: ls.int("static_eyecatcher_at")? as usize,
        static_version: ls.int("static_version")? as usize,
        static_version_length: ls.int("static_version_length")? as usize,
        record_length: ls.int("record_length")? as usize,
        extent_id: ls.int("extent_id")? as usize,
        extent_base_page: ls.int("extent_base_page")? as usize,
        extent_size_code: ls.int("extent_size_code")? as usize,
        extent_size_shift: ls.int("extent_size_shift")?,
        extent_size_bias: ls.int("extent_size_bias")?,
        lid_directory: ls.int("lid_directory")?,
        lid_directory_eyecatcher: encoded(ls.text("lid_directory_eyecatcher")?, "lid_directory_eyecatcher")?,
        lid_eyecatcher_at: ls.int("lid_eyecatcher_at")? as usize,
        lid_header_length: ls.int("lid_header_length")? as usize,
        lid_record_length: ls.int("lid_record_length")? as usize,
        lid_count_mask: ls.int("lid_count_mask")?,
        lid_size_units: ls.int("lid_size_units")? as usize,
        lid_unit: ls.int("lid_unit")?,
        lid_location: ls.int("lid_location")? as usize,
        lid_first_sector: ls.int("lid_first_sector")? as usize,
        b_copy_lid_bit: ls.int("b_copy_lid_bit")?,
    })
}

/// The LID an object's A or B copy is kept under.
pub fn lid_of(oid: &str, side: Side, profile: &Profile) -> Result<u64, MediumError> {
    let n = u64::from_str_radix(oid, 16).or_else(|_| refuse(format!("{oid:?} is not an object id")))?;
    Ok(n | if side == Side::B { layout(profile)?.b_copy_lid_bit } else { 0 })
}

/// Page `n` of the disk: its eight sectors' data, a short read padded with zeros.
fn page(fh: &mut Disk, path: &Path, n: u64) -> Result<Vec<u8>, MediumError> {
    let mut blk = fh.read_at(n * PAGE as u64, PAGE).map_err(|e| io_error(path, e))?;
    blk.resize(PAGE, 0);
    let mut out = Vec::with_capacity(0x1000);
    for i in 0..SECTORS_PER_PAGE {
        out.extend_from_slice(&blk[i * SECTOR + SECTOR_HEADER..(i + 1) * SECTOR]);
    }
    Ok(out)
}

fn be32(b: &[u8], at: usize) -> u64 {
    u32::from_be_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]]) as u64
}

/// Reads of a DASD image as its disk unit reads it when that is not its file: `read(file,
/// offset, buf)` fills `buf` from the byte `offset`, `file` the image open for reading, in its
/// format (`buf` ends at the image's end).  A copy-on-write overlay's writes over the image, for
/// one.
pub type View = Rc<dyn Fn(&mut Store, u64, &mut [u8]) -> std::io::Result<()>>;

thread_local! {
    /// The views [`read_through`] puts in place on this thread, by image.
    static VIEWS: RefCell<Vec<(PathBuf, View)>> = RefCell::new(Vec::new());
}

/// `f` run with each image of `views` read through its view, on this thread: every read of the
/// load source while it runs ([`static_directory`], [`LoadSourceDirectory`], ...) sees the image
/// as its unit does.
pub fn read_through<T>(views: Vec<(PathBuf, View)>, f: impl FnOnce() -> T) -> T {
    struct Put(Vec<(PathBuf, View)>);
    impl Drop for Put {
        fn drop(&mut self) {
            VIEWS.with(|v| *v.borrow_mut() = std::mem::take(&mut self.0));
        }
    }
    let _put = Put(VIEWS.with(|v| std::mem::replace(&mut *v.borrow_mut(), views)));
    f()
}

fn view_of(path: &Path) -> Option<View> {
    let same = |p: &Path| p == path || std::fs::canonicalize(p).ok().is_some_and(|p| std::fs::canonicalize(path).is_ok_and(|q| p == q));
    VIEWS.with(|v| v.borrow().iter().find(|(p, _)| same(p)).map(|(_, view)| view.clone()))
}

/// A DASD image open for reading, raw or qcow2: its file, through its view when it has one.
struct Disk {
    file: Store,
    view: Option<View>,
}

impl Disk {
    fn len(&self) -> std::io::Result<u64> {
        self.file.size()
    }
}

impl ReadAt for Disk {
    fn read_at(&mut self, offset: u64, len: usize) -> std::io::Result<Vec<u8>> {
        let end = (offset + len as u64).min(self.file.size()?);
        let mut out = vec![0u8; end.saturating_sub(offset) as usize];
        match &self.view {
            Some(view) => view(&mut self.file, offset, &mut out)?,
            None => self.file.read_at(offset, &mut out)?,
        }
        Ok(out)
    }
}

/// `len` bytes of the DASD image `path` from `offset` (a short read at its end), read through
/// its view when [`read_through`] gives it one.
pub fn read_image(path: &Path, offset: u64, len: usize) -> Result<Vec<u8>, MediumError> {
    open(path)?.read_at(offset, len).map_err(|e| io_error(path, e))
}

fn open(path: &Path) -> Result<Disk, MediumError> {
    Ok(Disk { file: Store::open(path, false).map_err(|e| io_error(path, e))?, view: view_of(path) })
}

/// One extent of a segment's address space, kept on contiguous pages from `base`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Extent {
    /// Where in the segment it starts.
    pub start: u64,
    /// Its length in bytes.
    pub length: u64,
    /// Its first page.
    pub base: u64,
}

/// Segment -> its extents, in address order.
pub type StaticDirectory = BTreeMap<u64, Vec<Extent>>;

/// The address the first sector of page `n` names (its low 12 bits aside), `None` past the
/// disk's end.
fn named(fh: &mut Disk, path: &Path, ls: &Layout, n: u64) -> Result<Option<u64>, MediumError> {
    let head = fh.read_at(n * PAGE as u64 + ls.sector_address as u64, 4).map_err(|e| io_error(path, e))?;
    Ok((head.len() == 4).then(|| be32(&head, 0) & !0xFFF))
}

/// The extents the records of a directory's header page `head` (from the header records) and
/// table page `table` keep: every record opening ffffffff.
fn directory_extents(path: &Path, ls: &Layout, head: &[u8], table: &[u8]) -> Result<StaticDirectory, MediumError> {
    let mut out: StaticDirectory = BTreeMap::new();
    for e in head[ls.header_records..].chunks_exact(ls.record_length).chain(table.chunks_exact(ls.record_length)) {
        if e[..4] != [0xff; 4] {
            continue;
        }
        let start = (u16::from_be_bytes([e[ls.extent_id], e[ls.extent_id + 1]]) as u64) << 16;
        let code = e[ls.extent_size_code] as u64;
        let Some(length) = (code >> ls.extent_size_shift).checked_sub(ls.extent_size_bias).and_then(|n| 1u64.checked_shl(n as u32))
        else {
            return refuse(format!("{}: a static directory record's size code {code:#04x} is no length", path.display()));
        };
        let base = be32(e, ls.extent_base_page);
        out.entry(start >> 24).or_default().push(Extent { start: start & 0xFF_FFFF, length, base });
    }
    for extents in out.values_mut() {
        extents.sort();
    }
    Ok(out)
}

/// The load source's static directory: every segment's extents in address order, and the
/// directory's version.
///
/// No page is declared.  A directory's header page is a page whose first sector names the
/// directory's address and that carries the eyecatcher; its table page is `table_pages` after
/// it, and names the table's address.  A disk may keep more than one (a directory for older code
/// beside the one in use, describing no licensed internal code): the static directory is the
/// first, in the disk's order, that places the LID directory -- the page its records put the LID
/// directory's address on carries the LID directory's eyecatcher.  Every page passed over is
/// named, with why, when none is the static directory.  The scan stops there: an earlier
/// directory that places the LID directory too is taken, and one whose extents are not those
/// the LID directory's records were written under is refused at the first copy it places
/// elsewhere ([`kept_where_named`]).
pub fn static_directory(path: &Path, profile: &Profile) -> Result<(StaticDirectory, String), MediumError> {
    let ls = layout(profile)?;
    let mut fh = open(path)?;
    let pages = fh.len().map_err(|e| io_error(path, e))? / PAGE as u64;
    let (lid_seg, lid_off) = (ls.lid_directory >> 24, ls.lid_directory & 0xFF_FFFF);
    let at = ls.static_eyecatcher_at;
    let mut passed = Vec::new();
    let mut no_eyecatcher: Option<(u64, Vec<u8>, usize)> = None;
    for n in 0..pages {
        if named(&mut fh, path, &ls, n)? != Some(ls.static_directory) {
            continue;
        }
        let head = page(&mut fh, path, n)?;
        if head[at..at + ls.eyecatcher.len()] != ls.eyecatcher[..] {
            no_eyecatcher.get_or_insert((n, head, 0)).2 += 1;
            continue;
        }
        let t = n + ls.table_pages;
        if named(&mut fh, path, &ls, t)? != Some(ls.directory_table) {
            passed.push(format!("page {n:#x}: its table page {t:#x} does not name the table's address {:#x}", ls.directory_table));
            continue;
        }
        let directory = match directory_extents(path, &ls, &head, &page(&mut fh, path, t)?) {
            Ok(directory) => directory,
            Err(e) => {
                passed.push(format!("page {n:#x}: {}", e.message));
                continue;
            }
        };
        match lid_directory_page(&mut fh, path, &ls, &directory)? {
            Ok(_) => {}
            Err(Unplaced::Nowhere(why)) => {
                passed.push(format!("page {n:#x}: places no LID directory ({why})"));
                continue;
            }
            Err(Unplaced::NotOne(lid_page, found)) => {
                passed.push(format!("page {n:#x}: places the LID directory on page {lid_page:#x}, which is not one (eyecatcher {found})"));
                continue;
            }
        }
        let ver = ebcdic::cp037_decode(&head[ls.static_version..ls.static_version + ls.static_version_length]);
        return Ok((directory, ver));
    }
    if let Some((n, head, count)) = no_eyecatcher {
        let others = if count > 1 { format!(" (and {} other page(s) naming its address)", count - 1) } else { String::new() };
        passed.push(format!(
            "page {n:#x} is not a static directory (eyecatcher {}){others}",
            bytes_repr(&head[at..at + ls.eyecatcher.len()])
        ));
    }
    if passed.is_empty() {
        return refuse(format!(
            "{}: no page's sectors name the static directory's address {:#x} -- an unfinished or non-load-source image",
            path.display(),
            ls.static_directory
        ));
    }
    refuse(format!(
        "{}: no static directory places the LID directory (segment {lid_seg:#04x} +{lid_off:#x}) -- an unfinished or \
         non-load-source image: {}",
        path.display(),
        passed.join("; ")
    ))
}

/// The disk page that keeps byte `off` of `segment`: base + page bias + (the distance from its
/// extent's start >> 12), in the extent that holds it.
pub fn page_of(directory: &StaticDirectory, segment: u64, off: u64, profile: &Profile) -> Result<u64, MediumError> {
    page_in(directory, segment, off, layout(profile)?.page_bias)
}

/// [`page_of`], the page bias `bias`.
fn page_in(directory: &StaticDirectory, segment: u64, off: u64, bias: u64) -> Result<u64, MediumError> {
    let Some(extents) = directory.get(&segment) else {
        return refuse(format!("segment {segment:#04x} is not in the static directory"));
    };
    match extents.iter().find(|x| x.start <= off && off < x.start + x.length) {
        Some(x) => Ok(x.base + bias + ((off - x.start) >> 12)),
        None => {
            let runs: Vec<String> = extents.iter().map(|x| format!("+{:#x}..+{:#x}", x.start, x.start + x.length)).collect();
            refuse(format!(
                "segment {segment:#04x} +{off:#x} is in no extent of the static directory (the segment's extents: {})",
                runs.join(", ")
            ))
        }
    }
}

/// The disk sector (512 data bytes) that keeps byte `off` of `segment`.
pub fn first_sector(directory: &StaticDirectory, segment: u64, off: u64, profile: &Profile) -> Result<u64, MediumError> {
    Ok(page_of(directory, segment, off, profile)? * SECTORS_PER_PAGE as u64 + ((off & 0xFFF) >> 9))
}

/// The disk pages that keep `size` bytes of `segment` from `off`, one per 4096-byte page of the
/// segment (a run may cross from one extent into the next).
pub fn pages(directory: &StaticDirectory, segment: u64, off: u64, size: u64, profile: &Profile) -> Result<Vec<u64>, MediumError> {
    let bias = layout(profile)?.page_bias;
    (off & !0xFFF..off + size.max(1)).step_by(0x1000).map(|a| page_in(directory, segment, a, bias)).collect()
}

/// `bytes` the way a refusal shows what it found: printable ASCII as itself, the rest as `\xNN`.
fn bytes_repr(bytes: &[u8]) -> String {
    let mut s = String::from("b'");
    for b in bytes {
        match b {
            b'\\' => s.push_str("\\\\"),
            b'\'' => s.push_str("\\'"),
            0x20..=0x7e => s.push(*b as char),
            _ => s.push_str(&format!("\\x{b:02x}")),
        }
    }
    s.push('\'');
    s
}

/// `size` bytes of `segment` from its offset `off`.
pub fn read_segment(
    path: &Path, directory: &StaticDirectory, segment: u64, off: u64, size: u64, profile: &Profile,
) -> Result<Vec<u8>, MediumError> {
    let skip = (off & 0xfff) as usize;
    let mut out = Vec::with_capacity(size as usize + skip + 0x1000);
    let mut fh = open(path)?;
    for n in pages(directory, segment, off, size, profile)? {
        out.extend_from_slice(&page(&mut fh, path, n)?);
    }
    Ok(out[skip..skip + size as usize].to_vec())
}

/// The whole of `segment` as the static directory keeps it: every extent's bytes at its offset,
/// zeros where no extent is.
pub fn segment_bytes(path: &Path, directory: &StaticDirectory, segment: u64, profile: &Profile) -> Result<Vec<u8>, MediumError> {
    let Some(extents) = directory.get(&segment).filter(|x| !x.is_empty()) else {
        return refuse(format!("segment {segment:#04x} is not in the static directory"));
    };
    let mut out = vec![0u8; extents.iter().map(|x| x.start + x.length).max().unwrap_or(0) as usize];
    for x in extents {
        let bytes = read_segment(path, directory, segment, x.start, x.length, profile)?;
        out[x.start as usize..(x.start + x.length) as usize].copy_from_slice(&bytes);
    }
    Ok(out)
}

/// [(effective address, code)] of every function named `name` in the licensed internal code the
/// link loader pages in from the load source's static segments (`[image.load_source]
/// linked_code_segments`, the first and the last; a segment of the range the static directory
/// does not name is not read): code in no placed object, run at its segment's own effective
/// address, ffffffff_SS000000 + its offset.  A function is found by its descriptor
/// ([`crate::symbols::Descriptor`], of any format version): the whole name (EBCDIC, ending in a
/// zero byte) at the descriptor's name offset, the function's entry at its entry offset; its
/// code runs from the entry to the traceback marker after it.  In address order.
pub fn linked_functions(path: &Path, directory: &StaticDirectory, name: &str, profile: &Profile) -> Result<Vec<(u64, Vec<u8>)>, MediumError> {
    let desc = crate::symbols::Descriptor::from_profile(profile)?;
    let range = profile.layout("load_source")?.ints("linked_code_segments")?;
    let [first, last] = range[..] else {
        return refuse(format!("the role table's linked_code_segments {range:x?} is not [first, last]"));
    };
    let mut segs: BTreeMap<u64, Vec<u8>> = BTreeMap::new();
    for seg in directory.keys().copied().filter(|s| (first..=last).contains(s)) {
        segs.insert(seg, segment_bytes(path, directory, seg, profile)?);
    }
    let mut key = encoded(name, "symbol")?;
    key.push(0);
    let mut found = BTreeSet::new();
    for data in segs.values() {
        for k in find_all(data, &key) {
            let Some(d) = k.checked_sub(desc.name) else { continue };
            if desc.format_at(data, d).is_none() {
                continue;
            }
            let e = d + desc.entry;
            let ea = u64::from_be_bytes(data[e..e + 8].try_into().expect("eight bytes"));
            if ea >> 32 == 0xFFFF_FFFF {
                found.insert(ea);
            }
        }
    }
    let mut out = Vec::new();
    for ea in found {
        let (seg, off) = ((ea >> 24) & 0xFF, (ea & 0xFF_FFFF) as usize);
        if let std::collections::btree_map::Entry::Vacant(e) = segs.entry(seg) {
            e.insert(segment_bytes(path, directory, seg, profile)?);
        }
        let code = &segs[&seg];
        let end = code.get(off..).and_then(|rest| rest.windows(4).position(|w| w == desc.traceback_mark)).map(|n| off + n);
        let Some(end) = end.filter(|end| *end > off) else {
            return refuse(format!("the function {name} at {ea:#x} has no traceback marker after it"));
        };
        out.push((ea, code[off..end - (end - off) % 4].to_vec()));
    }
    Ok(out)
}

/// Where the LID directory keeps a LID: its segment, its offset in it, its size, and its first
/// 512-byte sector on the disk.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Lid {
    pub segment: u64,
    pub offset: u64,
    pub size: u64,
    pub first_sector: u64,
}

/// The load source's LID directory: every LID it keeps in a segment, and the LIDs it keeps
/// some other way (a location whose high word is not ffffffff), which no IPL places from.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LidDirectory {
    pub in_segments: BTreeMap<u64, Lid>,
    pub elsewhere: BTreeSet<u64>,
}

impl LidDirectory {
    /// Where `lid` is kept in a segment.
    pub fn get(&self, lid: u64) -> Option<Lid> {
        self.in_segments.get(&lid).copied()
    }
}

/// Why a static directory does not place the LID directory.
enum Unplaced {
    /// The LID directory's address is in none of its extents (why).
    Nowhere(String),
    /// The page it puts that address on, and the eyecatcher found there: not a LID directory.
    NotOne(u64, String),
}

/// The page the LID directory opens on where `directory` places it, and that page's data.
fn lid_directory_page(
    fh: &mut Disk, path: &Path, ls: &Layout, directory: &StaticDirectory,
) -> Result<Result<(u64, Vec<u8>), Unplaced>, MediumError> {
    let (seg, off) = (ls.lid_directory >> 24, ls.lid_directory & 0xFF_FFFF);
    let n = match page_in(directory, seg, off, ls.page_bias) {
        Ok(n) => n,
        Err(e) => return Ok(Err(Unplaced::Nowhere(e.message))),
    };
    let data = page(fh, path, n)?;
    let (at, eye) = (ls.lid_eyecatcher_at, &ls.lid_directory_eyecatcher);
    if data[at..at + eye.len()] != eye[..] {
        return Ok(Err(Unplaced::NotOne(n, bytes_repr(&data[at..at + eye.len()]))));
    }
    Ok(Ok((n, data)))
}

/// The load source's LID directory, where its static directory `directory` places it.
pub fn lid_directory(path: &Path, directory: &StaticDirectory, profile: &Profile) -> Result<LidDirectory, MediumError> {
    let ls = layout(profile)?;
    let (seg, off) = (ls.lid_directory >> 24, ls.lid_directory & 0xFF_FFFF);
    let unplaced = |why: String| MediumError::not_on_the_load_source(format!("{}: the LID directory (segment {seg:#04x} +{off:#x}): {why}", path.display()));
    let mut fh = open(path)?;
    // a directory `static_directory` returns places it; another may not
    let mut raw = match lid_directory_page(&mut fh, path, &ls, directory)? {
        Ok((_, raw)) => raw,
        Err(Unplaced::Nowhere(why)) => return Err(unplaced(why)),
        Err(Unplaced::NotOne(n, found)) => return refuse(format!("{}: page {n:#x} is not a LID directory (eyecatcher {found})", path.display())),
    };
    let count = (be32(&raw, 0) & ls.lid_count_mask) as usize;
    let need = ls.lid_header_length + ls.lid_record_length * count;
    // the first page is the one read
    for n in pages(directory, seg, off, need as u64, profile).map_err(|e| unplaced(e.message))?.into_iter().skip(1) {
        raw.extend_from_slice(&page(&mut fh, path, n)?);
    }
    let mut out = LidDirectory::default();
    for o in (ls.lid_header_length..need).step_by(ls.lid_record_length) {
        let lid = be32(&raw, o);
        let first_sector = be32(&raw, o + ls.lid_first_sector);
        let units = be32(&raw, o + ls.lid_size_units);
        let (hi, lo) = (be32(&raw, o + ls.lid_location), be32(&raw, o + ls.lid_location + 4));
        if hi == 0xFFFF_FFFF {
            let rec = Lid { segment: (lo >> 24) & 0xFF, offset: lo & 0xFF_FFFF, size: units * ls.lid_unit, first_sector };
            out.in_segments.insert(lid, rec);
        } else {
            out.elsewhere.insert(lid);
        }
    }
    if out.in_segments.is_empty() {
        return refuse(format!("{}: the LID directory keeps no LID in a segment", path.display()));
    }
    Ok(out)
}

/// A real address held in a doubleword pointer.
const REAL: u64 = (1 << 52) - 1;

fn not_placeable<T>(message: String) -> Result<T, MediumError> {
    Err(MediumError::not_placeable(message))
}

/// What a load table is read with (`[image.layout]`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TableLayout {
    /// The boot control block's doubleword that holds the load table's real address.
    pub load_table_pointer: u64,
    /// Entries read at most (a table, not a chain).
    pub load_table_max: u64,
    /// The object-id high byte that stands for the declared model.
    pub model_wildcard: u64,
    /// The object-id high bytes a load table may name.
    pub model_ids: Vec<u64>,
}

impl TableLayout {
    pub fn from_profile(profile: &Profile) -> Result<TableLayout, MediumError> {
        let lay = profile.layout("layout")?;
        Ok(TableLayout {
            load_table_pointer: lay.int("load_table_pointer")?,
            load_table_max: lay.int("load_table_max")?,
            model_wildcard: lay.int("model_wildcard")?,
            model_ids: lay.ints("model_ids")?,
        })
    }
}

/// Where in the vector object its load table is: the boot control block's doubleword at
/// `load_table_pointer` holds the table's real address (the vector object is placed at
/// `vector_base`).  The table must start inside the vector object and leave room for one entry.
pub fn load_table_offset(vector: &[u8], vector_base: u64, layout: &TableLayout) -> Result<usize, MediumError> {
    let fits = |at: u64, room: usize| vector.len() >= room && at <= (vector.len() - room) as u64;
    let at = layout.load_table_pointer.wrapping_sub(vector_base);
    if layout.load_table_pointer < vector_base || !fits(at, 8) {
        return not_placeable(format!(
            "the boot control block's load-table pointer (real {:#x}) is outside the vector object ({:#x} bytes at real \
             {vector_base:#x})",
            layout.load_table_pointer,
            vector.len()
        ));
    }
    let a = at as usize;
    let ptr = u64::from_be_bytes(vector[a..a + 8].try_into().unwrap_or([0; 8]));
    let off = (ptr & REAL).wrapping_sub(vector_base);
    if (ptr & REAL) < vector_base || !fits(off, 16) {
        return not_placeable(format!(
            "the boot control block (real {:#x}) names the load table at {ptr:#x}, outside the vector object ({:#x} bytes at \
             real {vector_base:#x})",
            layout.load_table_pointer,
            vector.len()
        ));
    }
    Ok(off as usize)
}

/// (object id, size, real address) of the vector object's load table (16-byte entries: object
/// id u32, size u32, real u64; a zero id ends it, at most `load_table_max` are read, and the
/// table ends with the vector object).  An id whose high byte is the model wildcard is the
/// declared model's variant (the vector object's high byte); any other high byte the layout does
/// not name is refused rather than guessed.
pub fn load_table(
    vector: &[u8], vector_base: u64, layout: &TableLayout, vector_object: &str,
) -> Result<Vec<(String, u64, u64)>, MediumError> {
    let off = load_table_offset(vector, vector_base, layout)?;
    let model = u64::from_str_radix(vector_object.get(..2).unwrap_or(""), 16)
        .or_else(|_| not_placeable(format!("{vector_object:?} is not an object id")))?;
    let mut out = Vec::new();
    for i in 0..layout.load_table_max as usize {
        let at = off + 16 * i;
        if at + 16 > vector.len() {
            break;
        }
        let (mut oid, size) = (be32(vector, at), be32(vector, at + 4));
        let addr = (be32(vector, at + 8) << 32) | be32(vector, at + 12);
        if oid == 0 {
            break;
        }
        if oid >> 24 == layout.model_wildcard {
            oid = (oid & 0x00FF_FFFF) | (model << 24);
        } else if !layout.model_ids.contains(&(oid >> 24)) {
            return not_placeable(format!(
                "load table entry {i}: unrecognised object id high byte {:#x} in {oid:08x} - refusing to guess",
                oid >> 24
            ));
        }
        out.push((format!("{oid:08x}"), size, addr & REAL));
    }
    Ok(out)
}

/// `data` (an object's copy) at the load table's `size`: a copy may be longer than the entry
/// when the excess is zeros, and is then cut to it.  Any other difference is refused.
pub fn fitted<'a>(label: &str, data: &'a [u8], size: u64) -> Result<&'a [u8], MediumError> {
    let n = data.len() as u64;
    if n == size {
        return Ok(data);
    }
    if n > size {
        if data[size as usize..].iter().all(|b| *b == 0) {
            return Ok(&data[..size as usize]);
        }
        return not_placeable(format!(
            "load table says {label} is {size:#x} bytes but its copy is {n:#x}, and the excess is not zeros - refusing to \
             truncate"
        ));
    }
    not_placeable(format!("load table says {label} is {size:#x} bytes but its copy is only {n:#x} - refusing to place it"))
}

/// Refuse a LID whose first sector (as its LID record says) is not where the static directory
/// puts its segment and offset.
fn kept_where_named(
    path: &Path, directory: &StaticDirectory, lids: &LidDirectory, lid: u64, what: &str, profile: &Profile,
) -> Result<(), MediumError> {
    let rec = lids.in_segments[&lid];
    let at = first_sector(directory, rec.segment, rec.offset, profile)?;
    if rec.first_sector != at {
        return refuse(format!(
            "{}: the LID directory keeps {what} (LID {lid:08x}) at segment {:#04x} +{:#x} from sector {:#x}, and the static \
             directory puts that address at sector {at:#x}",
            path.display(),
            rec.segment,
            rec.offset,
            rec.first_sector
        ));
    }
    Ok(())
}

/// The installed load source as the object directory an A or B IPL places from.
///
/// The objects are the ones the side's own vector names in its load table, each read from the
/// LID of its id on that side; an object the LID directory keeps no copy of is zeros of the
/// recorded size.  Objects are keyed by their A copy's location (or their real address when
/// there is no A copy), the way the disc's LID directory keys them, so a placement reads the
/// same numbers with or without the disc.
pub struct LoadSourceDirectory {
    pub path: PathBuf,
    pub side: Side,
    pub cache_dir: Option<PathBuf>,
    pub directory: StaticDirectory,
    pub version: String,
    pub lids: LidDirectory,
    /// (object id, size, real address) per load-table entry.
    pub table: Vec<(String, u64, u64)>,
    /// Object id -> where the placed side keeps it, `None` for zeros.
    placed: BTreeMap<String, Option<Lid>>,
    objs: Vec<Obj>,
    raw: RefCell<HashMap<String, Rc<Vec<u8>>>>,
    profile: &'static Profile,
}

impl LoadSourceDirectory {
    /// The `side` copy ("a" or "b") of the load source on the DASD image `path`.
    pub fn new(path: &Path, side: &str, cache_dir: Option<&Path>) -> Result<LoadSourceDirectory, MediumError> {
        let vector = profile::default().image().text("vector_object")?.to_string();
        LoadSourceDirectory::with_vector(path, side, cache_dir, &vector)
    }

    /// The same, the objects the ones the vector object `vector` names in its load table (the
    /// hardware environment's model vector object, which the installed load source keeps beside
    /// the profile's).
    pub fn with_vector(path: &Path, side: &str, cache_dir: Option<&Path>, vector: &str) -> Result<LoadSourceDirectory, MediumError> {
        let found = static_directory(path, profile::default())?;
        LoadSourceDirectory::from_static(path, side, cache_dir, vector, found)
    }

    /// The same, from the static directory and its version `found` already read off `path` (by
    /// [`static_directory`]): the disk is not scanned again.
    pub fn from_static(
        path: &Path, side: &str, cache_dir: Option<&Path>, vector: &str, found: (StaticDirectory, String),
    ) -> Result<LoadSourceDirectory, MediumError> {
        let profile = profile::default();
        let side = Side::parse(side)?;
        let vector = vector.to_string();
        let (directory, version) = found;
        let lids = lid_directory(path, &directory, profile)?;
        let shown = path.display();
        let vlid = lid_of(&vector, side, profile)?;
        let Some(Lid { segment: seg, offset: off, size: vsize, .. }) = lids.get(vlid) else {
            return refuse(if lids.elsewhere.contains(&vlid) {
                format!("{shown}: the LID directory keeps LID {vlid:08x} (the vector's {} copy) outside any segment", side.letter())
            } else {
                format!("{shown}: the LID directory has no LID {vlid:08x} (the vector's {} copy)", side.letter())
            });
        };
        kept_where_named(path, &directory, &lids, vlid, &format!("the vector's {} copy", side.letter()), profile)?;
        let vblob = read_segment(path, &directory, seg, off, vsize, profile)?;
        let vector_base = profile.image().int("vector_base")?;
        let mut table = load_table(&vblob, vector_base, &TableLayout::from_profile(profile)?, &vector)
            .or_else(|e| refuse(format!("{shown}: the {} copy's vector: {e}", side.letter())))?;
        // the entry at the vector's own base is the vector, named by the object placed, not by the
        // table's model-wildcard spelling (81900703 names its own slot 8F900702 -> 81900702, which
        // no LID keeps; the placement reads it the same way)
        for entry in table.iter_mut().filter(|(_, _, real)| *real == vector_base) {
            entry.0 = vector.clone();
        }
        if table.is_empty() {
            return refuse(format!("{shown}: the {} copy's vector carries no load table", side.letter()));
        }
        let mut placed = BTreeMap::new();
        let mut objs = Vec::with_capacity(table.len());
        for (label, size, real) in &table {
            let a = lids.get(lid_of(label, Side::A, profile)?);
            let lid = lid_of(label, side, profile)?;
            // a record kept outside any segment is a reservation, zeros like one with no record
            let here = lids.get(lid);
            if here.is_none() && a.is_some() {
                return refuse(format!(
                    "{shown}: the LID directory keeps object {label}'s A copy and no {} copy (no LID {lid:08x})",
                    side.letter()
                ));
            }
            if let Some(Lid { segment: seg, offset: off, size: kept, .. }) = here {
                if !directory.contains_key(&seg) {
                    return refuse(format!(
                        "{shown}: the LID directory keeps object {label}'s {} copy in segment {seg:#04x}, which the \
                         static directory does not name",
                        side.letter()
                    ));
                }
                kept_where_named(path, &directory, &lids, lid, &format!("object {label}'s {} copy", side.letter()), profile)?;
                // every page is kept
                pages(&directory, seg, off, *size, profile)?;
                // a copy longer than its entry places when the excess is zeros: a tail the static
                // directory does not keep is not zeros
                let tail = kept > *size && pages(&directory, seg, off + *size, kept - *size, profile).is_ok();
                let fits = kept == *size || (tail && fitted(label, &read_segment(path, &directory, seg, off, kept, profile)?, *size).is_ok());
                if !fits {
                    return refuse(format!(
                        "{shown}: the LID directory keeps object {label}'s {} copy as {kept:#x} bytes, and the load \
                         table places {size:#x}",
                        side.letter()
                    ));
                }
            }
            placed.insert(label.clone(), here);
            objs.push(Obj::new(label, 0, *size, a.map_or(*real, |a| (a.segment << 24) | a.offset), false));
        }
        Ok(LoadSourceDirectory {
            path: path.to_path_buf(),
            side,
            cache_dir: cache_dir.map(Path::to_path_buf),
            directory,
            version,
            lids,
            table,
            placed,
            objs,
            raw: RefCell::new(HashMap::new()),
            profile,
        })
    }

    /// Where the placed side keeps this object, `(segment << 24) | offset`, or `None` when it is
    /// not kept (zeros).
    pub fn load_address(&self, oid: &str) -> Option<u64> {
        self.placed.get(oid).copied().flatten().map(|l| (l.segment << 24) | l.offset)
    }

    /// (object id, real base, size) per load-table entry: this copy as a placement would lay it
    /// out.
    pub fn real_objects(&self) -> Vec<(String, u64, u64)> {
        self.table.iter().map(|(label, size, real)| (label.clone(), *real, *size)).collect()
    }

    /// `n` bytes at the real address `real` of this copy as a placement would lay it out, read
    /// off the load source without placing it.
    pub fn read_real(&self, real: u64, n: u64) -> Result<Vec<u8>, MediumError> {
        for (label, size, base) in &self.table {
            if *base <= real && real + n <= base + size {
                let data = self.read(self.get(label)?)?;
                let at = (real - base) as usize;
                return Ok(data[at.min(data.len())..(at + n as usize).min(data.len())].to_vec());
            }
        }
        refuse(format!("real {real:#x}..{:#x} is in no object of the {} copy's load table", real + n, self.side.letter()))
    }
}

impl ObjectDirectory for LoadSourceDirectory {
    fn objects(&self) -> &[Obj] {
        &self.objs
    }

    fn cache_dir(&self) -> Option<&Path> {
        self.cache_dir.as_deref()
    }

    fn describe(&self) -> String {
        format!(
            "the load source {}, {} copy (static directory {}, {} objects in the load table)",
            self.path.display(),
            self.side.letter(),
            self.version,
            self.table.len()
        )
    }

    fn get(&self, obj_id: &str) -> Result<&Obj, MediumError> {
        let id = obj_id.to_lowercase();
        match self.objs.iter().rev().find(|o| o.obj_id == id) {
            Some(o) => Ok(o),
            None => refuse(format!("no object {obj_id} in the load source's load table")),
        }
    }

    fn read(&self, o: &Obj) -> Result<Rc<Vec<u8>>, MediumError> {
        if let Some(got) = self.raw.borrow().get(&o.obj_id) {
            return Ok(got.clone());
        }
        let data = match self.placed.get(&o.obj_id).copied().flatten() {
            Some(l) => read_segment(&self.path, &self.directory, l.segment, l.offset, o.byte_len, self.profile)?,
            // the bss reservation: zeros
            None => vec![0u8; o.byte_len as usize],
        };
        let data = Rc::new(data);
        self.raw.borrow_mut().insert(o.obj_id.clone(), data.clone());
        Ok(data)
    }

    /// The segment the placed copy of this object is kept in, or `None` (zeros).
    fn segment(&self, obj_id: &str) -> Option<u64> {
        self.placed.get(obj_id).copied().flatten().map(|l| l.segment)
    }

    /// What was placed from where, one line per object: the placed copy's segment and offset
    /// (and the A copy's, for a B copy).
    fn lines(&self) -> Vec<String> {
        let profile = self.profile;
        let side = self.side.letter();
        let mut out = vec![format!(
            "placing the {side} copy from {} (static directory {}, {} segments in {} extents)",
            self.path.display(),
            self.version,
            self.directory.len(),
            self.directory.values().map(Vec::len).sum::<usize>()
        )];
        for (label, size, real) in &self.table {
            let Some(Lid { segment: seg, offset: off, .. }) = self.placed.get(label).copied().flatten() else {
                let kept = lid_of(label, self.side, profile).ok().filter(|lid| self.lids.elsewhere.contains(lid));
                let how = if kept.is_some() { "kept outside any segment" } else { "no copy kept" };
                out.push(format!("  {label} -> real {real:#x}: {how}, zeros of {size:#x} bytes"));
                continue;
            };
            let mut pair = String::new();
            if self.side == Side::B {
                if let Some(a) = lid_of(label, Side::A, profile).ok().and_then(|lid| self.lids.get(lid)) {
                    pair = format!("; its A copy segment {:#04x} +{:#x}", a.segment, a.offset);
                }
            }
            let lid = lid_of(label, self.side, profile).unwrap_or(0);
            out.push(format!(
                "  {label} -> real {real:#x} <- {side} copy, segment {seg:#04x} +{off:#x} (LID {lid:08x}), {size:#x} bytes \
                 (page {:#x}){pair}",
                page_of(&self.directory, seg, off, profile).unwrap_or(0)
            ));
        }
        out
    }

    /// Every object placed from this side, keyed by where the placed side keeps it: what the
    /// function-name tables of the placed copy are built from.
    fn copies(&self) -> Result<Option<Copies>, MediumError> {
        let mut out: Copies = Vec::new();
        for o in &self.objs {
            if let Some(at) = self.load_address(&o.obj_id) {
                out.push((o.obj_id.clone(), at, self.read(o)?.to_vec()));
            }
        }
        Ok(Some(out))
    }

    /// The side's copy of every object the load table does not place that holds a descriptor
    /// `wanted` names: one is read when a descriptor at one of the pointers into it names a
    /// function in its record's span (a marker matched in data gives a pointer no descriptor is
    /// at).  A copy whose first sector is not where the static directory puts it, or that runs
    /// past its segment's extents, is left out.
    fn descriptor_copies(&self, wanted: &BTreeMap<u64, (u64, u64)>) -> Result<Copies, MediumError> {
        let desc = crate::symbols::Descriptor::from_profile(self.profile)?;
        let b_bit = layout(self.profile)?.b_copy_lid_bit;
        let read = |l: &Lid, from: u64, to: u64| {
            read_segment(&self.path, &self.directory, l.segment, l.offset + from, to.min(l.size) - from, self.profile).ok()
        };
        let mut out = Vec::new();
        for (lid, l) in &self.lids.in_segments {
            let at = (l.segment << 24) | l.offset;
            let oid = format!("{:08x}", lid & !b_bit);
            if (lid & b_bit != 0) != (self.side == Side::B) || self.placed.contains_key(&oid) {
                continue;
            }
            let named = wanted.range(at..at + l.size).any(|(p, span)| {
                let (from, to) = desc.around(p - at);
                read(l, from, to).is_some_and(|near| desc.names(&near, (p - at - from) as usize, *span))
            });
            if !named {
                continue;
            }
            let what = format!("object {oid}'s {} copy", self.side.letter());
            if kept_where_named(&self.path, &self.directory, &self.lids, *lid, &what, self.profile).is_err() {
                continue;
            }
            if let Some(data) = read(l, 0, l.size) {
                out.push((oid, at, data));
            }
        }
        Ok(out)
    }
}

// ---- the copy's description of itself ----------------------------------------------------------

/// The layout of the description blocks (`[image.self_description]`).
struct Description {
    eyecatchers: [(&'static str, Vec<u8>, usize); 2],
    side_byte: usize,
    sides: Vec<(Side, u8)>,
    segment_list: usize,
    segment_list_end: usize,
    /// Where the nucleus block keeps its format word, and the header layouts of the formats
    /// that lay the side byte and the segment list out elsewhere than the default.
    format_word: usize,
    header_formats: Vec<(u64, Header)>,
    entries: usize,
    entry_length: usize,
    entry_segment: usize,
    entry_mask: usize,
    entry_real: usize,
    entry_size: usize,
    segmented_ea: u64,
    unsegmented_ea: u64,
    entries_max: u64,
}

/// Where a block's header keeps the copy's side byte and its segment list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Header {
    side_byte: usize,
    segment_list: usize,
    segment_list_end: usize,
}

fn description(profile: &Profile) -> Result<Description, MediumError> {
    let sd = profile.layout("self_description")?;
    let n = |key: &str| sd.int(key).map(|v| v as usize);
    let sides = sd.sub("sides")?;
    let formats = sd.sub("header_formats")?;
    let mut header_formats = Vec::new();
    for key in formats.table().keys() {
        let Some(format) = key.strip_prefix("format_").and_then(|f| f.parse::<u64>().ok()) else {
            return Err(MediumError::from(profile::ProfileError(format!(
                "[image.self_description] header_formats: the key {key} is not format_<number>"
            ))));
        };
        let h = formats.sub(key)?;
        let at = |k: &str| h.int(k).map(|v| v as usize);
        header_formats.push((
            format,
            Header { side_byte: at("side_byte")?, segment_list: at("segment_list")?, segment_list_end: at("segment_list_end")? },
        ));
    }
    Ok(Description {
        format_word: n("format_word")?,
        header_formats,
        eyecatchers: [
            ("nucleus", encoded(sd.text("nucleus_eyecatcher")?, "nucleus_eyecatcher")?, n("nucleus_count")?),
            ("service", encoded(sd.text("service_eyecatcher")?, "service_eyecatcher")?, n("service_count")?),
        ],
        side_byte: n("side_byte")?,
        sides: vec![(Side::A, sides.int("a")? as u8), (Side::B, sides.int("b")? as u8)],
        segment_list: n("segment_list")?,
        segment_list_end: n("segment_list_end")?,
        entries: n("entries")?,
        entry_length: n("entry_length")?,
        entry_segment: n("entry_segment")?,
        entry_mask: n("entry_mask")?,
        entry_real: n("entry_real")?,
        entry_size: n("entry_size")?,
        segmented_ea: sd.int("segmented_ea")?,
        unsegmented_ea: sd.int("unsegmented_ea")?,
        entries_max: sd.int("entries_max")?,
    })
}

/// One entry of a description block: a run of real storage (`real`, `size` bytes) the link
/// loader maps at an effective address (`ea`, from the entry's segment and 24-bit offset), for
/// the IPL types in `mask`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Mapping {
    pub mask: u8,
    pub real: u64,
    pub size: u64,
    pub segment: u8,
    pub ea: u64,
}

/// The [`Mapping`] of the description-block entry at `data[at..]`: its segment byte and 24-bit
/// offset name the effective address, `segmented_ea | segment << 24 | offset`, or with segment
/// 0 the unsegmented form (`unsegmented_ea | offset`).
fn entry(data: &[u8], at: usize, sd: &Description) -> Mapping {
    let seg = data[at + sd.entry_segment];
    let off = be32(data, at + sd.entry_segment) & 0xFF_FFFF;
    let ea = if seg != 0 { sd.segmented_ea | (seg as u64) << 24 | off } else { sd.unsegmented_ea | off };
    Mapping { mask: data[at + sd.entry_mask], real: be32(data, at + sd.entry_real), size: be32(data, at + sd.entry_size), segment: seg, ea }
}

/// One description block found in a placed object.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Block {
    /// "nucleus" or "service".
    pub kind: &'static str,
    /// The object it is in, and where.
    pub object: String,
    pub at: usize,
    /// The header's side byte.
    pub side: u8,
    /// The header's segment list.
    pub segments: Vec<u8>,
    /// The segments its entries name.
    pub mapped: Vec<u8>,
    /// Its entries.
    pub entries: Vec<Mapping>,
}

/// Every offset `needle` is at in `data`, the next looked for past the one found.
fn find_all(data: &[u8], needle: &[u8]) -> Vec<usize> {
    let mut out = Vec::new();
    let (Some(first), n) = (needle.first(), needle.len()) else { return out };
    let mut at = 0;
    while at + n <= data.len() {
        match data[at..=data.len() - n].iter().position(|b| b == first) {
            Some(k) => {
                let i = at + k;
                if &data[i..i + n] == needle {
                    out.push(i);
                    at = i + n;
                } else {
                    at = i + 1;
                }
            }
            None => break,
        }
    }
    out
}

/// The header layout of the copy's blocks: the one its nucleus block's format word names in
/// `header_formats`, else the default.  The copy says which it is (its first nucleus block, in
/// the objects' order), not the release.
fn copy_header(objects: &[Placed], sd: &Description) -> Header {
    let default = Header { side_byte: sd.side_byte, segment_list: sd.segment_list, segment_list_end: sd.segment_list_end };
    let (_, eye, _) = &sd.eyecatchers[0];
    let format = objects.iter().find_map(|(_, _, data)| {
        find_all(data, eye).into_iter().find(|at| at + sd.entries <= data.len()).map(|at| be32(data, at + sd.format_word))
    });
    format.and_then(|f| sd.header_formats.iter().find(|(n, _)| *n == f).map(|(_, h)| *h)).unwrap_or(default)
}

/// A placed object as the description check takes it: its id, the segment it is kept in (or
/// `None`), its bytes.
pub type Placed = (String, Option<u64>, Rc<Vec<u8>>);

/// Every description block in the placed objects, nucleus blocks first, each kind in the
/// objects' order.
pub fn description_blocks(objects: &[Placed], profile: &Profile) -> Result<Vec<Block>, MediumError> {
    let sd = description(profile)?;
    let header = copy_header(objects, &sd);
    let mut out = Vec::new();
    for (kind, eye, count_at) in &sd.eyecatchers {
        for (oid, _seg, data) in objects {
            for at in find_all(data, eye) {
                if at + sd.entries > data.len() {
                    return not_its_own(format!(
                        "the {kind} description block in {oid} +{at:#x} is cut short by the end of the object"
                    ));
                }
                let head = &data[at..at + sd.entries];
                let count = be32(data, at + count_at);
                if count > sd.entries_max {
                    return not_its_own(format!(
                        "the {kind} description block in {oid} +{at:#x} counts {count} entries, more than a block holds \
                         ({})",
                        sd.entries_max
                    ));
                }
                let first = at + sd.entries;
                let entries: Vec<Mapping> = (0..count as usize)
                    .filter(|i| first + sd.entry_length * (i + 1) <= data.len())
                    .map(|i| entry(data, first + sd.entry_length * i, &sd))
                    .collect();
                out.push(Block {
                    kind,
                    object: oid.clone(),
                    at,
                    side: head[header.side_byte],
                    segments: head[header.segment_list..header.segment_list_end].iter().copied().filter(|b| *b != 0).collect(),
                    mapped: entries.iter().map(|e| e.segment).collect(),
                    entries,
                });
            }
        }
    }
    Ok(out)
}

fn hex_list(segments: impl IntoIterator<Item = u8>) -> String {
    let s: Vec<String> = segments.into_iter().map(|s| format!("{s:02x}")).collect();
    if s.is_empty() {
        "none".to_string()
    } else {
        s.join(" ")
    }
}

/// Hold the placed copy to its own description: its vector object carries exactly one nucleus
/// block, whose side byte is the side placed, and every placed object's segment is one a block
/// names (in its header's segment list or in an entry).  The service blocks' side bytes are
/// reported, not checked: their header is not laid out alike in every release.  `objects` is
/// the placed objects, the vector object first.  Returns the report lines; refuses as
/// [`crate::medium::Refusal::NotItsOwnCopy`].
pub fn check_description(objects: &[Placed], side: Side, profile: &Profile) -> Result<Vec<String>, MediumError> {
    check_blocks(objects, &description_blocks(objects, profile)?, side, profile)
}

/// [`check_description`] with the objects' blocks found already.
pub fn check_blocks(objects: &[Placed], blocks: &[Block], side: Side, profile: &Profile) -> Result<Vec<String>, MediumError> {
    let sd = description(profile)?;
    // The vector object is the one PLACED (`objects` leads with it): the profile's, or under the
    // hardware environment the declared model's.
    let profiles = profile.image().text("vector_object")?;
    let vector = objects.first().map_or(profiles, |(oid, _, _)| oid.as_str());
    let nuclei: Vec<&Block> = blocks.iter().filter(|b| b.kind == "nucleus").collect();
    if nuclei.len() != 1 || nuclei[0].object != vector {
        let found: Vec<String> = nuclei.iter().map(|b| format!("{} +{:#x}", b.object, b.at)).collect();
        return not_its_own(format!(
            "the copy carries {} nucleus description block(s) ({}), and its vector object {vector} must carry exactly one",
            nuclei.len(),
            if found.is_empty() { "none".to_string() } else { found.join(", ") }
        ));
    }
    let want = sd.sides.iter().find(|(s, _)| *s == side).map_or(0, |(_, v)| *v);
    let got = nuclei[0].side;
    if got != want {
        let named = sd.sides.iter().find(|(_, v)| *v == got).map_or("no side", |(s, _)| s.letter());
        return not_its_own(format!(
            "its nucleus description block ({vector} +{:#x}) says side {got:02x} ({named}), and the {} copy was placed \
             (side {want:02x})",
            nuclei[0].at,
            side.letter()
        ));
    }
    let named: BTreeSet<u8> = blocks.iter().flat_map(|b| b.segments.iter().chain(&b.mapped).copied()).collect();
    let stray: Vec<String> = objects
        .iter()
        .filter_map(|(oid, seg, _)| seg.filter(|s| !named.contains(&(*s as u8)) || *s > 0xFF).map(|s| (oid, s)))
        .map(|(oid, s)| format!("{oid} from segment {s:#04x}"))
        .collect();
    if !stray.is_empty() {
        return not_its_own(format!(
            "its description blocks name segments {}, and the copy placed {}",
            hex_list(named.iter().copied()),
            stray.join(", ")
        ));
    }
    let mut lines = vec![format!("the copy's own description: {} block(s), every placed object's segment named", blocks.len())];
    for b in blocks {
        lines.push(format!(
            "  {} block in {} +{:#x}: side byte {:02x}{}, segments {}, entries in {}",
            b.kind,
            b.object,
            b.at,
            b.side,
            if b.kind == "nucleus" { " (checked)" } else { "" },
            hex_list(b.segments.iter().copied()),
            hex_list(b.mapped.iter().copied().collect::<BTreeSet<u8>>())
        ));
    }
    Ok(lines)
}

// ---- where the placed copy's code executes ----------------------------------------------------

const M32: u64 = 0xFFFF_FFFF;

/// A run of placed storage the copy's description blocks map, and the base its code executes
/// under.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Form {
    /// The run's real addresses, `hi` exclusive.
    pub lo: u64,
    pub hi: u64,
    /// The low 32 bits of the mapped effective address less the real address.
    pub base: u64,
    /// The placed object that holds the run.
    pub object: String,
    /// The effective address the run is mapped at.
    pub ea: u64,
}

/// Every run of the placed objects the copy's description blocks map, and the base its code
/// executes under.  This is the image's own map of effective to real addresses (the link
/// loader's); a block repeated in two objects (the service block) counts once.  `placed` is
/// (object id, real base, size).  An entry that maps storage in no placed object (or across the
/// end of one) is left out: it describes no placed code.
pub fn execution_forms(blocks: &[Block], placed: &[(String, u64, u64)]) -> Vec<Form> {
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    for e in blocks.iter().flat_map(|b| &b.entries) {
        if e.size == 0 {
            continue;
        }
        let holder = placed.iter().find(|(_, base, size)| *base <= e.real && e.real + e.size <= base + size);
        let Some((oid, _, _)) = holder else { continue };
        if !seen.insert((e.real, e.size, e.ea)) {
            continue;
        }
        out.push(Form { lo: e.real, hi: e.real + e.size, base: e.ea.wrapping_sub(e.real) & M32, object: oid.clone(), ea: e.ea });
    }
    out
}

/// A DASD image the tests build: a static directory, a LID directory and the copies it keeps.
#[cfg(test)]
pub(crate) mod testing {
    use super::*;
    use std::fs::File;
    use std::io::{Seek, SeekFrom, Write};

    /// Write `data` as page `n` of the image: eight sectors, each a zero header and 512 bytes.
    pub fn write_page(fh: &mut File, n: u64, data: &[u8]) {
        write_named_page(fh, n, data, None);
    }

    /// The same, each sector's header naming `address` at `sector_address` when given, with the
    /// low 12 bits nonzero and different per sector.
    pub fn write_named_page(fh: &mut File, n: u64, data: &[u8], address: Option<u64>) {
        let ls = layout(profile::default()).unwrap();
        let mut page = data.to_vec();
        page.resize(0x1000, 0);
        fh.seek(SeekFrom::Start(n * PAGE as u64)).unwrap();
        for (i, sector) in page.chunks(512).enumerate() {
            let mut header = [0u8; SECTOR_HEADER];
            if let Some(address) = address {
                let named = address as u32 | 0x10 | (i as u32) << 8;
                header[ls.sector_address..ls.sector_address + 4].copy_from_slice(&named.to_be_bytes());
            }
            fh.write_all(&header).unwrap();
            fh.write_all(sector).unwrap();
        }
    }

    /// A copy the LID directory keeps: (LID, segment, offset, bytes).
    pub type Copy = (u64, u64, u64, Vec<u8>);

    /// What an image is built with besides its copies.
    #[derive(Clone, Default)]
    pub struct Options {
        /// The LID directory's own count, when not the copies'.
        pub count: Option<usize>,
        /// The LID directory's eyecatcher, when not the layout's.
        pub eyecatcher: Option<&'static str>,
        /// The static directory's eyecatcher, when not the layout's.
        pub static_eyecatcher: Option<&'static str>,
        /// LIDs whose record keeps them outside any segment.
        pub elsewhere: Vec<u64>,
        /// The segments of one 16 MB extent each, (segment, base page), when not [`BASES`].
        pub bases: Option<Vec<(u64, u64)>>,
        /// The static directory's records, (extent id, base page, size code), when not one 16
        /// MB extent per segment of `bases`.
        pub extents: Option<Vec<(u64, u64, u8)>>,
        /// LID -> the first sector its record names, when not where the static directory puts
        /// it.
        pub sectors: Vec<(u64, u64)>,
        /// The static directory's header page, when not [`STATIC_PAGE`] (its table page is the
        /// eighth after it).
        pub static_page: Option<u64>,
        /// The addresses of the static directory's pages their sectors do not name.
        pub unnamed: Vec<u64>,
        /// The static directory keeps no record of the LID directory's extent.
        pub no_lid_extent: bool,
        /// A directory for older code (the eyecatcher, its table page, a record of no licensed
        /// internal code) at this header page too, its table keeping these records,
        /// (extent id, base page, size code).
        pub older_code: Option<u64>,
        pub older_code_records: Vec<(u64, u64, u8)>,
        /// That directory's header page keeps the LID directory's extent, as the one in use's
        /// does: it places the LID directory too.
        pub older_code_places: bool,
    }

    /// The static directory's header page of the images the tests build.
    pub const STATIC_PAGE: u64 = 0x1100;
    /// The base page of the LID directory's extent (64 KB, from the start of its segment's
    /// 64 KB run that holds it).
    pub const LID_BASE: u64 = 0x1200;
    /// An extent's size code: 64 KB.
    pub const SIXTY_FOUR_KB: u8 = 0xB8;

    /// Segment -> base page of the images the tests build.
    pub const BASES: [(u64, u64); 4] = [(0x9A, 0x10), (0x9B, 0x400), (0x91, 0x800), (0x92, 0xC00)];
    /// An extent's size code: 16 MB.
    pub const SIXTEEN_MB: u8 = 0xF8;

    /// Static directory records, (extent id, base page, size code), of one 16 MB extent per
    /// segment.
    pub fn extents(bases: &[(u64, u64)]) -> Vec<(u64, u64, u8)> {
        bases.iter().map(|(seg, base)| (seg << 8, *base, SIXTEEN_MB)).collect()
    }

    /// Where the static directory of `extents` puts byte `off` of `seg` (`None`: in no extent).
    pub fn page_of(extents: &[(u64, u64, u8)], seg: u64, off: u64) -> Option<u64> {
        let ls = layout(profile::default()).unwrap();
        let addr = seg << 24 | off;
        extents.iter().find_map(|(xid, base, code)| {
            let (start, length) = (xid << 16, 1u64 << (*code as u64 >> ls.extent_size_shift).checked_sub(ls.extent_size_bias)?);
            (start <= addr && addr < start + length).then(|| base + ls.page_bias + ((addr - start) >> 12))
        })
    }

    /// A DASD image at `path` with a static directory of `opts.extents`, a LID directory of
    /// `copies`, each LID's first sector where the static directory puts it (or as
    /// `opts.sectors` overrides), and each copy's bytes there (a copy in no extent named, where
    /// the default extents would put it).
    pub fn image(path: &Path, copies: &[Copy], opts: &Options) {
        let ls = layout(profile::default()).unwrap();
        let extents = opts.extents.clone().unwrap_or_else(|| self::extents(opts.bases.as_deref().unwrap_or(&BASES)));
        let fallback = self::extents(&BASES);
        let mut fh = File::create(path).unwrap();
        let record = |xid: u64, base: u64, code: u8| {
            let mut rec = vec![0u8; ls.record_length];
            rec[..4].fill(0xff);
            rec[ls.extent_id..ls.extent_id + 2].copy_from_slice(&(xid as u16).to_be_bytes());
            rec[ls.extent_base_page..ls.extent_base_page + 4].copy_from_slice(&(base as u32).to_be_bytes());
            rec[ls.extent_size_code] = code;
            rec
        };
        let mut head = vec![0u8; ls.header_records];
        let eye = opts.static_eyecatcher.map_or(ls.eyecatcher.clone(), |e| ebcdic::cp037_encode(e).unwrap());
        head[ls.static_eyecatcher_at..ls.static_eyecatcher_at + eye.len()].copy_from_slice(&eye);
        head[ls.static_version..ls.static_version + ls.static_version_length].copy_from_slice(&ebcdic::cp037_encode("v9r9m00 ").unwrap());
        // the header page's record: the LID directory's segment, from the 64 KB run that holds it
        let lid_run = ls.lid_directory & !0xFFFF;
        if !opts.no_lid_extent {
            head.extend(record(lid_run >> 16, LID_BASE, SIXTY_FOUR_KB));
        }
        let named = |address: u64| (!opts.unnamed.contains(&address)).then_some(address);
        let head_page = opts.static_page.unwrap_or(STATIC_PAGE);
        write_named_page(&mut fh, head_page, &head, named(ls.static_directory));
        let table: Vec<u8> = extents.iter().flat_map(|(xid, base, code)| record(*xid, *base, *code)).collect();
        write_named_page(&mut fh, head_page + ls.table_pages, &table, named(ls.directory_table));
        if let Some(at) = opts.older_code {
            let mut old = head[..ls.header_records].to_vec();
            old[ls.static_version..ls.static_version + ls.static_version_length].copy_from_slice(&ebcdic::cp037_encode("v1r1m00 ").unwrap());
            if opts.older_code_places {
                old.extend(record(lid_run >> 16, LID_BASE, SIXTY_FOUR_KB));
            } else {
                // a record of a segment outside the licensed internal code's (not opening ffffffff)
                old.extend(vec![0x80; ls.record_length]);
            }
            write_named_page(&mut fh, at, &old, Some(ls.static_directory));
            let records: Vec<u8> = opts.older_code_records.iter().flat_map(|(xid, base, code)| record(*xid, *base, *code)).collect();
            write_named_page(&mut fh, at + ls.table_pages, &records, Some(ls.directory_table));
        }
        let mut lids = vec![0u8; ls.lid_header_length];
        lids[..4].copy_from_slice(&(0x8000_0000u32 | opts.count.unwrap_or(copies.len()) as u32).to_be_bytes());
        let eye = match opts.eyecatcher {
            Some(text) => ebcdic::cp037_encode(text).unwrap(),
            None => ls.lid_directory_eyecatcher.clone(),
        };
        lids[ls.lid_eyecatcher_at..ls.lid_eyecatcher_at + eye.len()].copy_from_slice(&eye);
        for (lid, seg, off, data) in copies {
            let where_ = |at: u64| page_of(&extents, *seg, at).or_else(|| page_of(&fallback, *seg, at));
            let first = where_(*off).unwrap_or(0) * 8 + ((off & 0xFFF) >> 9);
            let sector = opts.sectors.iter().find(|(l, _)| l == lid).map_or(first, |(_, s)| *s);
            let mut rec = vec![0u8; ls.lid_record_length];
            rec[..4].copy_from_slice(&(*lid as u32).to_be_bytes());
            rec[ls.lid_first_sector..ls.lid_first_sector + 4].copy_from_slice(&(sector as u32).to_be_bytes());
            rec[ls.lid_size_units..ls.lid_size_units + 4].copy_from_slice(&((data.len() as u64 / ls.lid_unit) as u32).to_be_bytes());
            // a copy `opts.elsewhere` names is kept outside any segment
            let hi = if opts.elsewhere.contains(lid) { 0 } else { 0xFFFF_FFFF_0000_0000u64 };
            rec[ls.lid_location..ls.lid_location + 8].copy_from_slice(&(hi | seg << 24 | off).to_be_bytes());
            lids.extend_from_slice(&rec);
            for (i, chunk) in data.chunks(0x1000).enumerate() {
                if chunk.iter().any(|b| *b != 0) {
                    write_page(&mut fh, where_(off + 0x1000 * i as u64).unwrap(), chunk);
                }
            }
        }
        for (i, chunk) in lids.chunks(0x1000).enumerate() {
            write_page(&mut fh, LID_BASE + ls.page_bias + ((ls.lid_directory - lid_run) >> 12) + i as u64, chunk);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::testing::{extents, image, Copy, Options, BASES, LID_BASE, SIXTEEN_MB, STATIC_PAGE};
    use super::*;
    use crate::medium::testing::temp_path;
    use crate::medium::Refusal;

    const VECTOR: &str = "80900702";
    const NUCLEUS: &str = "80900701";
    const BSS: &str = "80900818";
    const B: u64 = 0x8000;
    const NUCLEUS_AT: usize = 0x15C00;
    const TABLE_AT: usize = 0x14000;
    const TABLE: [(&str, u64, u64); 3] = [(VECTOR, 0x20000, 0x0), (NUCLEUS, 0x2000, 0x20000), (BSS, 0x1000, 0x22000)];

    fn id(oid: &str) -> u64 {
        u64::from_str_radix(oid, 16).unwrap()
    }

    fn sd() -> Description {
        description(profile::default()).unwrap()
    }

    /// A description block of `kind` at `buf[at..]`.
    fn block(buf: &mut [u8], at: usize, kind: &str, side: u8, segments: &[u8], mapped: &[u8], count: Option<u32>) {
        let sd = sd();
        let (_, eye, count_at) = sd.eyecatchers.iter().find(|(k, _, _)| *k == kind).unwrap();
        buf[at..at + eye.len()].copy_from_slice(eye);
        buf[at + sd.side_byte] = side;
        buf[at + sd.segment_list..at + sd.segment_list + segments.len()].copy_from_slice(segments);
        buf[at + count_at..at + count_at + 4].copy_from_slice(&count.unwrap_or(mapped.len() as u32).to_be_bytes());
        for (i, seg) in mapped.iter().enumerate() {
            buf[at + sd.entries + sd.entry_length * i + sd.entry_segment] = *seg;
        }
    }

    fn pointer() -> usize {
        profile::default().layout("layout").unwrap().int("load_table_pointer").unwrap() as usize
    }

    /// Write `table` at `at` in the vector `v`, and point the boot control block at it.
    fn put_table(v: &mut [u8], at: usize, table: &[(&str, u64, u64)]) {
        v[pointer()..pointer() + 8].copy_from_slice(&((1u64 << 63) | at as u64).to_be_bytes());
        for (i, (oid, size, real)) in table.iter().enumerate() {
            let e = at + 16 * i;
            v[e..e + 4].copy_from_slice(&(id(oid) as u32).to_be_bytes());
            v[e + 4..e + 8].copy_from_slice(&(*size as u32).to_be_bytes());
            v[e + 8..e + 16].copy_from_slice(&real.to_be_bytes());
        }
    }

    fn vector(side: u8, segments: Option<&[u8]>, table: &[(&str, u64, u64)]) -> Vec<u8> {
        let mut v = vec![0u8; 0x20000];
        put_table(&mut v, TABLE_AT, table);
        if let Some(segments) = segments {
            block(&mut v, NUCLEUS_AT, "nucleus", side, segments, &[], None);
        }
        v
    }

    fn a_vector() -> Vec<u8> {
        vector(0, Some(&[0x9A, 0x91, 0x80]), &TABLE)
    }

    fn b_vector() -> Vec<u8> {
        vector(1, Some(&[0x9B, 0x92, 0x80]), &TABLE)
    }

    fn filled(lid: u64, size: usize) -> Vec<u8> {
        (lid as u32).to_be_bytes().repeat(size / 4)
    }

    /// A load source keeping both copies: the copies of one object at different offsets in
    /// their segments, the nucleus object filled with its LID.
    fn copies_of(a: Vec<u8>, b: Vec<u8>, nucleus_size: usize) -> Vec<Copy> {
        let n = id(NUCLEUS);
        vec![
            (id(VECTOR), 0x9A, 0x1000, a),
            (id(VECTOR) | B, 0x9B, 0x201000, b),
            (n, 0x91, 0x20000, filled(n, nucleus_size)),
            (n | B, 0x92, 0x40000, filled(n | B, nucleus_size)),
        ]
    }

    fn copies() -> Vec<Copy> {
        copies_of(a_vector(), b_vector(), 0x2000)
    }

    fn disk(tag: &str, copies: &[Copy], opts: &Options) -> PathBuf {
        let path = temp_path(tag);
        image(&path, copies, opts);
        path
    }

    fn opened(tag: &str, copies: &[Copy], opts: &Options, side: &str) -> (PathBuf, Result<LoadSourceDirectory, MediumError>) {
        let path = disk(tag, copies, opts);
        let d = LoadSourceDirectory::new(&path, side, None);
        (path, d)
    }

    /// The refusal of opening `side` of an image of `copies`.
    fn refused(tag: &str, copies: &[Copy], opts: &Options, side: &str) -> MediumError {
        let (path, d) = opened(tag, copies, opts, side);
        std::fs::remove_file(path).unwrap();
        let e = d.err().expect(tag);
        assert_eq!(e.refusal, Refusal::NotOnTheLoadSource, "{e}");
        e
    }

    fn placed(d: &LoadSourceDirectory) -> Vec<Placed> {
        d.objects().iter().map(|o| (o.obj_id.clone(), d.segment(&o.obj_id), d.read(o).unwrap())).collect()
    }

    // ---- the directories -------------------------------------------------------------------

    #[test]
    fn the_directory_names_each_copy_its_segment_offset_and_size() {
        let path = disk("lids", &copies(), &Options::default());
        let lids = lids_of(&path).unwrap();
        let kept = |lid: u64| (lids.get(lid).unwrap().segment, lids.get(lid).unwrap().offset, lids.get(lid).unwrap().size);
        assert_eq!(kept(0x8090_0702), (0x9A, 0x1000, 0x20000));
        assert_eq!(kept(0x8090_8702), (0x9B, 0x201000, 0x20000));
        // the first sector: the 16 MB extent of segment 9b from base page 0x400, page 0x201
        assert_eq!(lids.get(0x8090_8702).unwrap().first_sector, (0x400 + bias() + 0x201) * 8);
        assert!(lids.elsewhere.is_empty());
        std::fs::remove_file(path).unwrap();
    }

    /// The LID directory of the image at `path`, where its static directory places it.
    fn lids_of(path: &Path) -> Result<LidDirectory, MediumError> {
        let (directory, _) = static_directory(path, profile::default())?;
        lid_directory(path, &directory, profile::default())
    }

    fn bias() -> u64 {
        layout(profile::default()).unwrap().page_bias
    }

    fn x(start: u64, length: u64, base: u64) -> Extent {
        Extent { start, length, base }
    }

    #[test]
    fn a_static_directory_record_is_an_extent_of_a_segment() {
        let extents = vec![(0xF200, 0x16000, 0xF0), (0xF280, 0x16800, 0xE8), (0xF2C0, 0x16C00, 0xE0), (0xF2E0, 0x16E00, 0xD8), (0x9A00, 0x10, 0xF8)];
        let path = disk("extents", &copies(), &Options { extents: Some(extents), ..Options::default() });
        let (directory, version) = static_directory(&path, profile::default()).unwrap();
        std::fs::remove_file(path).unwrap();
        assert_eq!(version, "v9r9m00 ");
        assert_eq!(directory[&0xF2], [x(0, 0x80_0000, 0x16000), x(0x80_0000, 0x40_0000, 0x16800), x(0xC0_0000, 0x20_0000, 0x16C00), x(0xE0_0000, 0x10_0000, 0x16E00)]);
        assert_eq!(directory[&0x9A], [x(0, 0x100_0000, 0x10)]);
        let p = profile::default();
        assert_eq!(page_of(&directory, 0xF2, 0, p).unwrap(), 0x16000 + bias());
        assert_eq!(page_of(&directory, 0xF2, 0x7F_F000, p).unwrap(), 0x16000 + bias() + 0x7FF);
        assert_eq!(page_of(&directory, 0xF2, 0x80_0000, p).unwrap(), 0x16800 + bias());
        assert_eq!(page_of(&directory, 0xF2, 0xEF_F123, p).unwrap(), 0x16E00 + bias() + 0xFF);
        assert_eq!(first_sector(&directory, 0xF2, 0x80_0600, p).unwrap(), (0x16800 + bias()) * 8 + 3);
        let e = page_of(&directory, 0xF2, 0xF0_0000, p).unwrap_err();
        assert!(e.message.contains("segment 0xf2 +0xf00000 is in no extent"), "{e}");
        assert!(page_of(&directory, 0xF3, 0, p).unwrap_err().message.contains("segment 0xf3 is not in the static directory"));
    }

    #[test]
    fn a_record_whose_size_code_is_no_length_is_refused() {
        let path = disk("code", &copies(), &Options { extents: Some(vec![(0x9A00, 0x10, 0x10)]), ..Options::default() });
        let e = static_directory(&path, profile::default()).unwrap_err();
        std::fs::remove_file(path).unwrap();
        assert!(e.message.contains("size code 0x10 is no length"), "{e}");
    }

    #[test]
    fn a_page_without_the_eyecatcher_is_not_a_lid_directory() {
        // a directory placing the LID directory's address there (the static directory places
        // none such: it is passed over)
        let path = disk("eye", &copies(), &Options { eyecatcher: Some("Elsewhere"), ..Options::default() });
        let ls = layout(profile::default()).unwrap();
        let directory = StaticDirectory::from([(ls.lid_directory >> 24, vec![x(ls.lid_directory & 0xFF_0000, 0x10000, LID_BASE)])]);
        let e = lid_directory(&path, &directory, profile::default()).unwrap_err();
        assert!(e.message.contains("is not a LID directory"), "{e}");
        assert!(static_directory(&path, profile::default()).unwrap_err().message.contains("which is not one"));
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn a_load_source_on_a_qcow2_image_reads_as_on_a_raw_one() {
        let raw = disk("qcow2-raw", &copies(), &Options::default());
        let bytes = std::fs::read(&raw).unwrap();
        let q = temp_path("qcow2-image");
        let _ = std::fs::remove_file(&q);
        let mut s = Store::create(&q, bytes.len() as u64, solstice_devices::dasd::Format::Qcow2).unwrap();
        s.write_at(0, &bytes).unwrap();
        drop(s);
        assert_eq!(static_directory(&q, profile::default()).unwrap(), static_directory(&raw, profile::default()).unwrap());
        let (d, w) = (LoadSourceDirectory::new(&q, "a", None).unwrap(), LoadSourceDirectory::new(&raw, "a", None).unwrap());
        assert_eq!(placed(&d), placed(&w), "every object placed from the qcow2 image as from the raw one");
        assert_eq!(read_image(&q, 0, 4096).unwrap(), read_image(&raw, 0, 4096).unwrap());
        std::fs::remove_file(raw).unwrap();
        std::fs::remove_file(q).unwrap();
    }

    #[test]
    fn an_image_read_through_its_view_is_the_load_source_the_view_holds() {
        // the view of a blank image reads another image's bytes: within read_through the blank
        // one is that load source, outside it is blank again
        let written = disk("view-written", &copies(), &Options::default());
        let blank = temp_path("view-blank");
        std::fs::write(&blank, vec![0u8; std::fs::metadata(&written).unwrap().len() as usize]).unwrap();
        let from = written.clone();
        let view: View = Rc::new(move |_file, offset, buf| {
            let got = std::fs::File::open(&from)?.read_at(offset, buf.len())?;
            buf[..got.len()].copy_from_slice(&got);
            Ok(())
        });
        let want = static_directory(&written, profile::default()).unwrap();
        assert!(static_directory(&blank, profile::default()).is_err(), "the blank file holds no load source");
        read_through(vec![(blank.clone(), view)], || {
            assert_eq!(static_directory(&blank, profile::default()).unwrap(), want);
            let d = LoadSourceDirectory::new(&blank, "a", None).unwrap();
            let w = LoadSourceDirectory::new(&written, "a", None).unwrap();
            assert_eq!(placed(&d), placed(&w), "every object read through the view");
            assert_eq!(read_image(&blank, 0, 64).unwrap(), read_image(&written, 0, 64).unwrap());
        });
        assert!(static_directory(&blank, profile::default()).is_err(), "the view goes with read_through");
        std::fs::remove_file(written).unwrap();
        std::fs::remove_file(blank).unwrap();
    }

    #[test]
    fn a_page_without_the_eyecatcher_is_not_a_static_directory() {
        let opts = Options { static_eyecatcher: Some("ELSEWHERE DIRECT"), ..Options::default() };
        let e = refused("static", &copies(), &opts, "a");
        assert!(e.message.contains("is not a static directory") && e.message.contains("an unfinished or non-load-source image"), "{e}");
    }

    #[test]
    fn the_static_directory_is_found_by_the_addresses_its_sectors_name_wherever_it_is() {
        let ls = layout(profile::default()).unwrap();
        let (path, _) = opened("found", &copies(), &Options::default(), "a");
        let (want, version) = static_directory(&path, profile::default()).unwrap();
        std::fs::remove_file(path).unwrap();
        for at in [0x40, STATIC_PAGE + 0x2000] {
            let (path, d) = opened("found", &copies(), &Options { static_page: Some(at), ..Options::default() }, "a");
            // a page carrying the eyecatcher whose sectors name no address is not the directory,
            // nor one naming its address without the eyecatcher
            let mut fh = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
            let mut decoy = vec![0u8; 0x40];
            decoy[ls.static_eyecatcher_at..ls.static_eyecatcher_at + ls.eyecatcher.len()].copy_from_slice(&ls.eyecatcher);
            super::testing::write_page(&mut fh, 0x20, &decoy);
            super::testing::write_named_page(&mut fh, 0x28, &[0x11; 0x40], Some(ls.static_directory));
            assert_eq!(static_directory(&path, profile::default()).unwrap(), (want.clone(), version.clone()));
            assert_eq!(d.unwrap().load_address(NUCLEUS), Some(0x9102_0000));
            std::fs::remove_file(path).unwrap();
        }
        // the LID directory's extent, from the header page's records
        assert_eq!(want[&(ls.lid_directory >> 24)], [x(ls.lid_directory & 0xFF_0000, 0x10000, LID_BASE)]);
    }

    #[test]
    fn an_image_whose_sectors_name_no_static_directory_is_refused() {
        let ls = layout(profile::default()).unwrap();
        let e = refused("unnamed", &copies(), &Options { unnamed: vec![ls.static_directory], ..Options::default() }, "a");
        assert!(e.message.ends_with(": no page's sectors name the static directory's address 0x9000000 -- an unfinished or non-load-source image"), "{e}");
        let e = refused("untabled", &copies(), &Options { unnamed: vec![ls.directory_table], ..Options::default() }, "a");
        let want = format!(": page {STATIC_PAGE:#x}: its table page {:#x} does not name the table's address 0x9008000", STATIC_PAGE + 8);
        assert!(e.message.ends_with(&want), "{e}");
        // a header page whose table page would be past the disk's end
        let path = disk("cut", &copies(), &Options::default());
        std::fs::OpenOptions::new().write(true).open(&path).unwrap().set_len((STATIC_PAGE + 1) * PAGE as u64).unwrap();
        let e = static_directory(&path, profile::default()).unwrap_err();
        std::fs::remove_file(path).unwrap();
        assert!(e.message.ends_with(&want), "{e}");
    }

    #[test]
    fn the_directory_placing_the_lid_directory_is_taken_beside_one_for_older_code() {
        let (path, _) = opened("live", &copies(), &Options::default(), "a");
        let want = static_directory(&path, profile::default()).unwrap();
        std::fs::remove_file(path).unwrap();
        // the older code's directory before the one in use, and after it; one whose record has
        // no length; one placing the LID directory's address on a page that is not one
        let bad = vec![(0x9A00, 0x10, 0x10)];
        let elsewhere = vec![(0x9001, 0x500, super::testing::SIXTY_FOUR_KB)];
        for (older_code, older_code_records) in
            [(0x40, Vec::new()), (STATIC_PAGE + 0x2000, Vec::new()), (0x40, bad), (0x40, elsewhere)]
        {
            let opts = Options { older_code: Some(older_code), older_code_records, ..Options::default() };
            let (path, d) = opened("older-code", &copies(), &opts, "b");
            assert_eq!(static_directory(&path, profile::default()).unwrap(), want);
            assert_eq!(d.unwrap().load_address(NUCLEUS), Some(0x9204_0000));
            std::fs::remove_file(path).unwrap();
        }
    }

    #[test]
    fn of_two_directories_placing_the_lid_directory_the_first_on_the_disk_is_the_static_directory() {
        // the same extents under another version: the earlier is taken, before the one in use
        // or after it
        for (older_code, version) in [(0x40, "v1r1m00 "), (STATIC_PAGE + 0x2000, "v9r9m00 ")] {
            let opts = Options { older_code: Some(older_code), older_code_records: extents(&BASES), older_code_places: true, ..Options::default() };
            let (path, d) = opened("two", &copies(), &opts, "a");
            assert_eq!(static_directory(&path, profile::default()).unwrap().1, version);
            assert_eq!(d.unwrap().load_address(NUCLEUS), Some(0x9102_0000));
            std::fs::remove_file(path).unwrap();
        }
        // an earlier one keeping a segment elsewhere than the LID directory's records were
        // written under: the first copy it places there is refused, not placed from its pages
        let mut stale = extents(&BASES);
        stale[2].1 = 0x1C00;
        let opts = Options { older_code: Some(0x40), older_code_records: stale, older_code_places: true, ..Options::default() };
        let e = refused("stale", &copies(), &opts, "a");
        assert!(e.message.contains("keeps object 80900701's A copy (LID 80900701) at segment 0x91 +0x20000 from sector"), "{e}");
    }

    #[test]
    fn no_directory_placing_the_lid_directory_is_refused_naming_every_page_passed_over() {
        let ls = layout(profile::default()).unwrap();
        let elsewhere = vec![(0x9001, 0x500, super::testing::SIXTY_FOUR_KB)];
        let opts = Options {
            older_code: Some(0x40),
            older_code_records: elsewhere,
            unnamed: vec![ls.directory_table],
            ..Options::default()
        };
        // the older code's table page names its address; the one in use's does not
        let path = disk("passed", &copies(), &opts);
        let mut fh = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
        super::testing::write_named_page(&mut fh, 0x20, &[0x11; 0x40], Some(ls.static_directory));
        super::testing::write_named_page(&mut fh, 0x30, &[0x11; 0x40], Some(ls.static_directory));
        let e = static_directory(&path, profile::default()).unwrap_err();
        std::fs::remove_file(path).unwrap();
        let want = format!(
            ": no static directory places the LID directory (segment 0x90 +0x11000) -- an unfinished or non-load-source image: \
             page 0x40: places the LID directory on page {:#x}, which is not one (eyecatcher b'\\x00\\x00\\x00\\x00\\x00\\x00\\x00\\x00\\x00'); \
             page {STATIC_PAGE:#x}: its table page {:#x} does not name the table's address 0x9008000; \
             page 0x20 is not a static directory (eyecatcher b'\\x11\\x11\\x11\\x11\\x11\\x11\\x11\\x11\\x11\\x11\\x11\\x11\\x11\\x11\\x11\\x11') \
             (and 1 other page(s) naming its address)",
            0x500 + bias() + 1,
            STATIC_PAGE + 8
        );
        assert!(e.message.ends_with(&want), "{e}");
        // a directory none of whose records places it
        let opts = Options { older_code: Some(0x40), no_lid_extent: true, ..Options::default() };
        let e = refused("no-lid", &copies(), &opts, "a");
        assert!(e.message.contains(": page 0x40: places no LID directory (segment 0x90 is not in the static directory); page 0x1100: places no"), "{e}");
        // a record whose size code is no length
        let opts = Options { older_code: Some(0x40), older_code_records: vec![(0x9A00, 0x10, 0x10)], no_lid_extent: true, ..Options::default() };
        let e = refused("no-length", &copies(), &opts, "a");
        assert!(e.message.contains(": page 0x40: "), "{e}");
        assert!(e.message.contains("a static directory record's size code 0x10 is no length"), "{e}");
    }

    #[test]
    fn a_table_address_that_is_not_a_page_past_the_directorys_is_refused() {
        for table in ["0x09000000", "0x08FFF000", "0x09008010"] {
            let text = crate::profile::DEFAULT_TABLE.replace("directory_table = 0x09008000", &format!("directory_table = {table}"));
            let p = Profile::from_text(&text, "t.toml").unwrap();
            let e = layout(&p).err().unwrap();
            assert!(e.message.contains("is not a page address past static_directory 0x9000000"), "{table}: {e}");
        }
    }

    #[test]
    fn the_lid_directory_is_read_where_the_static_directory_places_it() {
        // 300 records: the directory runs over three pages
        let mut many = copies();
        many.extend((0..296u64).map(|i| (0x8070_0000 + i, 0x9A, 0x80_0000, Vec::new())));
        let opts = Options { elsewhere: (0..296u64).map(|i| 0x8070_0000 + i).collect(), ..Options::default() };
        let path = disk("lidpages", &many, &opts);
        let lids = lids_of(&path).unwrap();
        std::fs::remove_file(path).unwrap();
        assert_eq!((lids.in_segments.len(), lids.elsewhere.len()), (4, 296));
        assert!(lids.elsewhere.contains(&0x8070_0127));
        let path = disk("nolid", &copies(), &Options::default());
        let e = lid_directory(&path, &StaticDirectory::new(), profile::default()).unwrap_err();
        std::fs::remove_file(path).unwrap();
        assert!(e.message.ends_with(": the LID directory (segment 0x90 +0x11000): segment 0x90 is not in the static directory"), "{e}");
        // a count whose records run past the directory's extent
        let e = refused("lidpast", &copies(), &Options { count: Some(0x800), ..Options::default() }, "a");
        assert!(e.message.contains(": the LID directory (segment 0x90 +0x11000): segment 0x90 +0x20000 is in no extent"), "{e}");
    }

    #[test]
    fn records_past_the_count_are_not_read() {
        let path = disk("count", &copies(), &Options { count: Some(1), ..Options::default() });
        assert_eq!(lids_of(&path).unwrap().in_segments.keys().copied().collect::<Vec<_>>(), [0x8090_0702]);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn a_copy_kept_outside_any_segment_is_zeros_and_says_so() {
        // the nucleus's A copy kept some other way: an A IPL places it as zeros and the report
        // says so; a B IPL places the B copy
        let opts = Options { elsewhere: vec![id(NUCLEUS)], ..Options::default() };
        let path = disk("elsewhere", &copies(), &opts);
        let lids = lids_of(&path).unwrap();
        assert!(lids.get(id(NUCLEUS)).is_none() && lids.elsewhere.contains(&id(NUCLEUS)));
        std::fs::remove_file(path).unwrap();
        let (path, d) = opened("elsewhere-a", &copies(), &opts, "a");
        let d = d.unwrap();
        assert_eq!(d.segment(NUCLEUS), None);
        assert!(d.read(d.get(NUCLEUS).unwrap()).unwrap().iter().all(|b| *b == 0));
        assert!(d.lines().iter().any(|l| l.contains("80900701 -> real") && l.contains("kept outside any segment, zeros")), "{:?}", d.lines());
        std::fs::remove_file(path).unwrap();
        let (path, d) = opened("elsewhere-b", &copies(), &opts, "b");
        assert_eq!(d.unwrap().segment(NUCLEUS), Some(0x92));
        std::fs::remove_file(path).unwrap();
        // the vector itself
        let opts = Options { elsewhere: vec![id(VECTOR)], ..Options::default() };
        let e = refused("elsewhere-v", &copies(), &opts, "a");
        assert!(e.message.contains("keeps LID 80900702 (the vector's A copy) outside any segment"), "{e}");
    }

    #[test]
    fn an_object_with_no_record_at_all_is_zeros() {
        let (path, d) = opened("bss", &copies(), &Options::default(), "a");
        let d = d.unwrap();
        assert_eq!(d.segment(BSS), None);
        assert!(d.read(d.get(BSS).unwrap()).unwrap().iter().all(|b| *b == 0));
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn a_linked_code_range_that_is_not_a_pair_is_refused() {
        let table = crate::profile::DEFAULT_TABLE.replace("linked_code_segments = [0xC1, 0xCA]", "linked_code_segments = [0xC1]");
        let p = Profile::from_text(&table, "t.toml").unwrap();
        let path = disk("range", &copies(), &Options::default());
        let (directory, _) = static_directory(&path, &p).unwrap();
        let e = linked_functions(&path, &directory, "f", &p).unwrap_err();
        std::fs::remove_file(path).unwrap();
        assert!(e.message.contains("linked_code_segments [c1] is not [first, last]"), "{e}");
    }

    // ---- placing a copy ---------------------------------------------------------------------

    #[test]
    fn each_copy_is_read_where_the_directory_keeps_it() {
        for (side, bit, vector_at, nucleus_at) in [("a", 0, 0x9A00_1000u64, 0x9102_0000u64), ("b", B, 0x9B20_1000, 0x9204_0000)] {
            let (path, d) = opened("copies", &copies(), &Options::default(), side);
            let d = d.unwrap();
            let table: Vec<(String, u64, u64)> = TABLE.iter().map(|(o, s, r)| (o.to_string(), *s, *r)).collect();
            assert_eq!(d.table, table);
            let nucleus = d.read(d.get(NUCLEUS).unwrap()).unwrap();
            assert_eq!(nucleus[..8], [((id(NUCLEUS) | bit) as u32).to_be_bytes(), ((id(NUCLEUS) | bit) as u32).to_be_bytes()].concat()[..]);
            assert_eq!((d.load_address(VECTOR), d.load_address(NUCLEUS)), (Some(vector_at), Some(nucleus_at)));
            // the function-name tables key either copy's objects by the A copy's location
            assert_eq!((d.get(NUCLEUS).unwrap().load_addr, d.get(VECTOR).unwrap().load_addr), (0x9102_0000, 0x9A00_1000));
            let copies = d.copies().unwrap().unwrap();
            assert_eq!(copies.iter().map(|c| c.0.as_str()).collect::<Vec<_>>(), [VECTOR, NUCLEUS]);
            assert_eq!((copies[1].1, &copies[1].2), (nucleus_at, &*nucleus));
            assert_eq!(d.covering(0x9102_0010).unwrap().obj_id, NUCLEUS);
            assert_eq!(d.read_real(0x20004, 4).unwrap(), ((id(NUCLEUS) | bit) as u32).to_be_bytes());
            assert!(d.read_real(0x30_0000, 4).unwrap_err().message.contains(&format!("is in no object of the {} copy's load table", side.to_uppercase())));
            assert!(d.get("80900999").unwrap_err().message.contains("no object 80900999 in the load source's load table"));
            assert_eq!(d.describe(), format!("the load source {}, {} copy (static directory v9r9m00 , 3 objects in the load table)", path.display(), side.to_uppercase()));
            std::fs::remove_file(path).unwrap();
        }
    }

    const DESCRIPTORS: &str = "80900711";

    /// The copies of [`copies`], each nucleus copy's one function with a traceback record
    /// pointing at its descriptor in the side's copy of [`DESCRIPTORS`] (segments 47 and 49),
    /// which the load table does not place; beside it on each side an object no record points
    /// into.
    fn described() -> (Vec<Copy>, Options) {
        let mark = crate::symbols::Descriptor::from_profile(profile::default()).unwrap().traceback_mark;
        let nucleus = |held: u64| {
            let mut n = [words(3), mark.clone(), vec![0; 4], ((held + 0x40) as u32).to_be_bytes().to_vec()].concat();
            n.resize(0x2000, 0);
            n
        };
        let descriptors = |entry: u64| {
            let mut d = [vec![0u8; 0x40], descriptor("nucleusFn__Fv", entry)].concat();
            d.resize(0x1000, 0);
            d
        };
        let (n, d) = (id(NUCLEUS), id(DESCRIPTORS));
        let copies = vec![
            (id(VECTOR), 0x9A, 0x1000, a_vector()),
            (id(VECTOR) | B, 0x9B, 0x201000, b_vector()),
            (n, 0x91, 0x20000, nucleus(0x4700_0000)),
            (n | B, 0x92, 0x40000, nucleus(0x4900_0000)),
            (d, 0x47, 0, descriptors(0xFFFF_FFFF_9102_0000)),
            (d | B, 0x49, 0, descriptors(0xFFFF_FFFF_9204_0000)),
            (0x8090_0712, 0x47, 0x10_0000, filled(0x8090_0712, 0x1000)),
            (0x8090_8712, 0x49, 0x10_0000, filled(0x8090_8712, 0x1000)),
        ];
        (copies, Options { bases: Some([&BASES[..], &[(0x47, 0x1400), (0x49, 0x1800)]].concat()), ..Options::default() })
    }

    /// A row of the nucleus's table: (start, end, name).
    type NucleusRow = (u64, u64, String);

    /// What a placement of `side` of the image `copies`/`opts` reads its names from: the objects
    /// read beside the placed copies for the descriptors `wanted` names, (object id, where kept),
    /// and the nucleus's rows, (start, end, name), as [`crate::symbols::copy_tables`] builds them.
    fn named(
        tag: &str, copies: &[Copy], opts: &Options, side: &str, wanted: &[(u64, (u64, u64))],
    ) -> (Vec<(String, u64)>, Vec<NucleusRow>) {
        let (path, d) = opened(tag, copies, opts, side);
        let d = d.unwrap();
        let more = d.descriptor_copies(&wanted.iter().copied().collect()).unwrap();
        let placed = d.copies().unwrap().unwrap();
        // the placed copies only: the descriptors' object is read for names and has no table
        assert_eq!(placed.iter().map(|c| c.0.as_str()).collect::<Vec<_>>(), [VECTOR, NUCLEUS]);
        let tables = crate::symbols::copy_tables(&d, placed, None).unwrap();
        std::fs::remove_file(path).unwrap();
        assert_eq!(tables.iter().map(|t| t.0.as_str()).collect::<Vec<_>>(), [VECTOR, NUCLEUS]);
        let rows = tables[1].1.rows.iter().map(|r| (r.start, r.end, r.name.clone())).collect();
        (more.into_iter().map(|(oid, at, _)| (oid, at)).collect(), rows)
    }

    /// The span of the function the nucleus's record closes, at `nucleus_at`.
    fn nucleus_span(nucleus_at: u64) -> (u64, u64) {
        (nucleus_at & 0xFF_FFFF, (nucleus_at + 0xC) & 0xFF_FFFF)
    }

    #[test]
    fn the_object_holding_the_placed_objects_descriptors_is_read_beside_them() {
        let (copies, opts) = described();
        for (side, nucleus_at, held_at) in [("a", 0x9102_0000u64, 0x4700_0000u64), ("b", 0x9204_0000, 0x4900_0000)] {
            let wanted = [(held_at + 0x40, nucleus_span(nucleus_at))];
            let (more, rows) = named("described", &copies, &opts, side, &wanted);
            assert_eq!(more, [(DESCRIPTORS.to_string(), held_at)]);
            // the nucleus's function is named from the descriptor there
            assert_eq!(rows, [(nucleus_at, nucleus_at + 0xC, "nucleusFn__Fv".to_string())]);
        }
    }

    /// [`described`] with every descriptor of format `version` (the same layout).
    fn described_as(version: u8) -> (Vec<Copy>, Options) {
        let (mut copies, opts) = described();
        let format = crate::symbols::Descriptor::from_profile(profile::default()).unwrap().format;
        for c in &mut copies[4..6] {
            c.3[0x40 + format] = version;
        }
        (copies, opts)
    }

    #[test]
    fn a_descriptor_of_another_format_version_is_read_beside_the_placed_objects() {
        for version in [2u8, 0x7f] {
            let (copies, opts) = described_as(version);
            for (side, nucleus_at, held_at) in [("a", 0x9102_0000u64, 0x4700_0000u64), ("b", 0x9204_0000, 0x4900_0000)] {
                let (more, rows) = named("described-format", &copies, &opts, side, &[(held_at + 0x40, nucleus_span(nucleus_at))]);
                assert_eq!(more, [(DESCRIPTORS.to_string(), held_at)], "format {version}");
                assert_eq!(rows, [(nucleus_at, nucleus_at + 0xC, "nucleusFn__Fv".to_string())], "format {version}");
            }
        }
    }

    #[test]
    fn a_descriptor_of_format_zero_or_naming_an_entry_outside_its_span_is_not_read() {
        let outside = (0x30_0000, 0x30_000C);
        for (version, span) in [(0u8, nucleus_span(0x9102_0000)), (1, outside), (2, outside)] {
            let (copies, opts) = described_as(version);
            let (path, d) = opened("described-refused", &copies, &opts, "a");
            let more = d.unwrap().descriptor_copies(&BTreeMap::from([(0x4700_0040, span)])).unwrap();
            std::fs::remove_file(path).unwrap();
            assert!(more.is_empty(), "format {version}");
        }
        // with nothing read beside it, the nucleus's function is not named
        let (copies, opts) = described_as(0);
        let (more, rows) = named("described-zero", &copies, &opts, "a", &[(0x4700_0040, nucleus_span(0x9102_0000))]);
        assert!(more.is_empty() && rows.is_empty(), "{more:?} {rows:?}");
    }

    #[test]
    fn a_pointer_no_descriptor_naming_its_function_is_at_reads_nothing() {
        // a marker matched in data: its pointer lands where no descriptor is, or on one naming
        // a function elsewhere
        let (copies, opts) = described();
        let span = nucleus_span(0x9102_0000);
        for wanted in [vec![(0x4700_0800, span)], vec![(0x4700_0040, (0x30_0000, 0x30_000C))], vec![(0x4710_0000, span)]] {
            let (path, d) = opened("stray", &copies, &opts, "a");
            let more = d.unwrap().descriptor_copies(&wanted.into_iter().collect()).unwrap();
            std::fs::remove_file(path).unwrap();
            assert!(more.is_empty());
        }
    }

    #[test]
    fn the_other_sides_copy_of_the_descriptors_object_is_not_read() {
        // the A nucleus's record points into the B copy of the descriptors' object
        let (mut copies, opts) = described();
        let mark = crate::symbols::Descriptor::from_profile(profile::default()).unwrap().traceback_mark;
        let mut nucleus = [words(3), mark, vec![0; 4], 0x4900_0040u32.to_be_bytes().to_vec()].concat();
        nucleus.resize(0x2000, 0);
        copies[2].3 = nucleus;
        let (more, rows) = named("other-side", &copies, &opts, "a", &[(0x4900_0040, nucleus_span(0x9102_0000))]);
        assert!(more.is_empty() && rows.is_empty(), "{more:?} {rows:?}");
    }

    #[test]
    fn a_descriptors_object_running_past_its_segments_extents_is_not_read() {
        // its first page where the static directory puts it, the rest in no extent: the IPL
        // places, its functions unnamed
        let (mut copies, mut opts) = described();
        copies.truncate(6);
        copies[4].3.resize(0x10_1000, 0);
        let mut x = extents(&BASES);
        x.extend([(0x4700, 0x1400, ONE_MB), (0x4900, 0x1800, SIXTEEN_MB)]);
        opts = Options { extents: Some(x), bases: None, ..opts };
        let (more, rows) = named("described-past", &copies, &opts, "a", &[(0x4700_0040, nucleus_span(0x9102_0000))]);
        assert!(more.is_empty() && rows.is_empty(), "{more:?} {rows:?}");
    }

    #[test]
    fn a_placed_object_a_record_points_past_is_not_read_twice() {
        // the nucleus kept longer than its entry (by zeros), its record pointing into the tail
        // the placement leaves out
        let mark = crate::symbols::Descriptor::from_profile(profile::default()).unwrap().traceback_mark;
        let mut nucleus = [words(3), mark, vec![0; 4], 0x9102_2800u32.to_be_bytes().to_vec()].concat();
        nucleus.resize(0x3000, 0);
        let (path, d) = opened("tail", &with_nucleus(nucleus), &Options::default(), "a");
        let more = d.unwrap().descriptor_copies(&BTreeMap::from([(0x9102_2800, nucleus_span(0x9102_0000))])).unwrap();
        std::fs::remove_file(path).unwrap();
        assert!(more.is_empty());
    }

    #[test]
    fn a_descriptors_object_whose_first_sector_is_not_where_the_static_directory_puts_it_is_not_read() {
        let (copies, mut opts) = described();
        opts.sectors = vec![(id(DESCRIPTORS), 0x77)];
        let (more, rows) = named("described-sector", &copies, &opts, "a", &[(0x4700_0040, nucleus_span(0x9102_0000))]);
        assert!(more.is_empty() && rows.is_empty(), "{more:?} {rows:?}");
    }

    #[test]
    fn an_object_the_directory_keeps_no_copy_of_is_zeros_keyed_by_its_real_address() {
        let (path, d) = opened("bss", &copies(), &Options::default(), "b");
        let d = d.unwrap();
        let o = d.get(BSS).unwrap();
        assert_eq!((d.read(o).unwrap().to_vec(), o.load_addr), (vec![0u8; 0x1000], 0x22000));
        assert_eq!((d.segment(BSS), d.load_address(BSS)), (None, None));
        assert!(d.lines().iter().any(|l| l.contains("80900818 -> real 0x22000: no copy kept, zeros")));
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn the_b_copys_report_names_its_a_copy_beside_it() {
        let (path, d) = opened("report", &copies(), &Options::default(), "b");
        let lines = d.unwrap().lines();
        assert!(lines[0].starts_with("placing the B copy from "), "{}", lines[0]);
        assert!(lines[2].contains("80900701 -> real 0x20000 <- B copy, segment 0x92 +0x40000 (LID 80908701), 0x2000 bytes"), "{}", lines[2]);
        assert!(lines[2].ends_with("its A copy segment 0x91 +0x20000"), "{}", lines[2]);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn a_side_that_is_neither_a_nor_b_is_refused() {
        let e = refused("side", &copies(), &Options::default(), "c");
        assert!(e.message.contains("the side is 'a' or 'b'"), "{e}");
        assert_eq!(Side::parse(" B ").unwrap(), Side::B);
    }

    #[test]
    fn a_vector_the_directory_does_not_keep_is_refused() {
        let kept: Vec<Copy> = copies().into_iter().filter(|c| c.0 != id(VECTOR) | B).collect();
        let e = refused("novector", &kept, &Options::default(), "b");
        assert!(e.message.contains("has no LID 80908702 (the vector's B copy)"), "{e}");
    }

    #[test]
    fn an_object_kept_as_an_a_copy_only_is_refused_on_the_b_side() {
        let kept: Vec<Copy> = copies().into_iter().filter(|c| c.0 != id(NUCLEUS) | B).collect();
        let (path, d) = opened("aonly", &kept, &Options::default(), "a");
        assert!(d.is_ok());
        std::fs::remove_file(path).unwrap();
        let e = refused("aonly", &kept, &Options::default(), "b");
        assert!(e.message.contains("keeps object 80900701's A copy and no B copy (no LID 80908701)"), "{e}");
    }

    #[test]
    fn a_copy_whose_size_is_not_the_load_tables_is_refused() {
        let e = refused("size", &copies_of(a_vector(), b_vector(), 0x1000), &Options::default(), "a");
        assert!(e.message.contains("keeps object 80900701's A copy as 0x1000 bytes, and the load table places 0x2000"), "{e}");
    }

    #[test]
    fn a_copy_kept_in_a_segment_the_static_directory_does_not_name_is_refused() {
        let bases = BASES.iter().copied().filter(|(s, _)| *s != 0x92).collect();
        let e = refused("noseg", &copies(), &Options { bases: Some(bases), ..Options::default() }, "b");
        assert!(e.message.contains("B copy in segment 0x92, which the static directory does not name"), "{e}");
    }

    #[test]
    fn a_vector_without_a_load_table_is_refused() {
        let e = refused("notable", &copies_of(vector(0, Some(&[0x9A, 0x91]), &[]), b_vector(), 0x2000), &Options::default(), "a");
        assert!(e.message.contains("A copy's vector carries no load table"), "{e}");
    }

    /// The copies, with the A nucleus object a page of 11s and a page of 22s at segment 91 `at`.
    fn split_nucleus(at: u64) -> Vec<Copy> {
        let data = [vec![0x11u8; 0x1000], vec![0x22u8; 0x1000]].concat();
        copies().into_iter().map(|c| if c.0 == id(NUCLEUS) { (c.0, 0x91, at, data.clone()) } else { c }).collect()
    }

    const TWO_MB: u8 = 0xE0;

    /// The default extents with segment 91 as two 2 MB extents, the second one optional.
    fn split_91(both: bool) -> Vec<(u64, u64, u8)> {
        let mut out: Vec<(u64, u64, u8)> = extents(&BASES).into_iter().filter(|x| x.0 >> 8 != 0x91).collect();
        out.push((0x9100, 0x800, TWO_MB));
        if both {
            out.push((0x9120, 0x2000, TWO_MB));
        }
        out
    }

    #[test]
    fn an_object_crossing_from_one_extent_into_the_next_is_read_from_both() {
        let (path, d) = opened("cross", &split_nucleus(0x1F_F000), &Options { extents: Some(split_91(true)), ..Options::default() }, "a");
        let d = d.unwrap();
        // its first page the last of segment 91's first extent, its second the first of the next
        assert_eq!(*d.read(d.get(NUCLEUS).unwrap()).unwrap(), [vec![0x11u8; 0x1000], vec![0x22u8; 0x1000]].concat());
        let line = &d.lines()[2];
        assert!(line.contains(&format!("segment 0x91 +0x1ff000 (LID 80900701), 0x2000 bytes (page {:#x})", 0x800 + bias() + 0x1FF)), "{line}");
        assert!(d.lines()[0].ends_with("(static directory v9r9m00 , 5 segments in 6 extents)"), "{}", d.lines()[0]);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn an_object_running_past_its_segments_extents_is_refused() {
        let e = refused("past", &split_nucleus(0x1F_F000), &Options { extents: Some(split_91(false)), ..Options::default() }, "a");
        assert!(e.message.contains("segment 0x91 +0x200000 is in no extent of the static directory"), "{e}");
    }

    #[test]
    fn an_object_starting_in_no_extent_is_refused() {
        let e = refused("start", &split_nucleus(0x40_0000), &Options { extents: Some(split_91(false)), ..Options::default() }, "a");
        assert!(e.message.contains("segment 0x91 +0x400000 is in no extent"), "{e}");
    }

    #[test]
    fn a_lid_whose_first_sector_is_not_where_the_static_directory_puts_it_is_refused() {
        let opts = Options { sectors: vec![(id(NUCLEUS) | B, 0x1234)], ..Options::default() };
        let (path, d) = opened("sector", &copies(), &opts, "a");
        assert!(d.is_ok());
        std::fs::remove_file(path).unwrap();
        let at = (0xC00 + bias() + 0x40) * 8;
        let e = refused("sector", &copies(), &opts, "b");
        assert!(
            e.message.contains(&format!(
                "keeps object 80900701's B copy (LID 80908701) at segment 0x92 +0x40000 from sector 0x1234, and the static \
                 directory puts that address at sector {at:#x}"
            )),
            "{e}"
        );
    }

    #[test]
    fn a_vector_whose_first_sector_is_elsewhere_is_refused() {
        let e = refused("vsector", &copies(), &Options { sectors: vec![(id(VECTOR), 8)], ..Options::default() }, "a");
        assert!(e.message.contains("keeps the vector's A copy (LID 80900702)"), "{e}");
    }

    /// The copies, with the A nucleus object's LID holding `data`.
    fn with_nucleus(data: Vec<u8>) -> Vec<Copy> {
        copies().into_iter().map(|c| if c.0 == id(NUCLEUS) { (c.0, c.1, c.2, data.clone()) } else { c }).collect()
    }

    #[test]
    fn a_copy_longer_than_its_entry_by_zeros_places_at_the_entrys_size() {
        let body = vec![0x5Au8; 0x2000];
        let (path, d) = opened("zeros", &with_nucleus([body.clone(), vec![0; 0x2000]].concat()), &Options::default(), "a");
        let d = d.unwrap();
        assert_eq!(*d.read(d.get(NUCLEUS).unwrap()).unwrap(), body);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn a_copy_longer_than_its_entry_by_anything_but_zeros_is_refused() {
        let mut data = [vec![0x5Au8; 0x2000], vec![0; 0x2000]].concat();
        data[0x3000] = 1;
        let e = refused("tail", &with_nucleus(data), &Options::default(), "a");
        assert!(e.message.contains("keeps object 80900701's A copy as 0x4000 bytes, and the load table places 0x2000"), "{e}");
    }

    #[test]
    fn the_load_table_is_read_where_the_boot_control_block_says() {
        let mut moved = a_vector();
        moved[TABLE_AT..TABLE_AT + 0x100].fill(0); // nothing at the usual place
        put_table(&mut moved, 0x8010, &TABLE);
        let (path, d) = opened("moved", &copies_of(moved, b_vector(), 0x2000), &Options::default(), "a");
        assert_eq!(d.unwrap().table.iter().map(|t| t.0.as_str()).collect::<Vec<_>>(), [VECTOR, NUCLEUS, BSS]);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn a_load_table_pointer_outside_the_vector_is_refused() {
        let mut v = a_vector();
        v[pointer()..pointer() + 8].copy_from_slice(&((1u64 << 63) | 0x40000).to_be_bytes());
        let e = refused("outside", &copies_of(v, b_vector(), 0x2000), &Options::default(), "a");
        assert!(e.message.contains("the A copy's vector: the boot control block (real 0x4020) names the load table at 0x8000000000040000, outside the vector"), "{e}");
        let lay = TableLayout::from_profile(profile::default()).unwrap();
        let e = load_table(&[0u8; 0x1000], 0, &lay, VECTOR).unwrap_err();
        assert!(e.message.contains("the boot control block's load-table pointer (real 0x4020) is outside the vector object"), "{e}");
        assert_eq!(e.refusal, Refusal::NotPlaceable);
    }

    #[test]
    fn a_load_table_naming_an_object_of_no_known_model_is_refused() {
        let mut v = a_vector();
        put_table(&mut v, TABLE_AT, &[(VECTOR, 0x20000, 0), ("7f900701", 0x2000, 0x20000)]);
        let e = refused("model", &copies_of(v, b_vector(), 0x2000), &Options::default(), "a");
        assert!(e.message.contains("load table entry 1: unrecognised object id high byte 0x7f in 7f900701 - refusing to guess"), "{e}");
        // the wildcard is the vector's own model
        let mut v = a_vector();
        put_table(&mut v, TABLE_AT, &[(VECTOR, 0x20000, 0), ("8f900701", 0x2000, 0x20000)]);
        let lay = TableLayout::from_profile(profile::default()).unwrap();
        assert_eq!(load_table(&v, 0, &lay, "81900702").unwrap()[1].0, "81900701");
    }

    #[test]
    fn fitted_cuts_a_zero_tail_and_refuses_anything_else() {
        assert_eq!(fitted("x", b"ab\0\0\0\0\0\0", 2).unwrap(), b"ab");
        assert_eq!(fitted("x", b"ab", 2).unwrap(), b"ab");
        let e = fitted("x", b"abc", 2).unwrap_err();
        assert!(e.message.contains("excess is not zeros") && e.refusal == Refusal::NotPlaceable, "{e}");
        assert!(fitted("x", b"a", 2).unwrap_err().message.contains("is only 0x1"));
    }

    // ---- the copy's own description ---------------------------------------------------------

    fn checked(tag: &str, copies: &[Copy], side: &str) -> (Vec<Placed>, Side) {
        let (path, d) = opened(tag, copies, &Options::default(), side);
        let d = d.unwrap();
        let out = placed(&d);
        std::fs::remove_file(path).unwrap();
        (out, d.side)
    }

    fn disagrees(objects: &[Placed], side: Side) -> String {
        let e = check_description(objects, side, profile::default()).unwrap_err();
        assert_eq!(e.refusal, Refusal::NotItsOwnCopy, "{e}");
        e.message
    }

    #[test]
    fn a_copy_that_agrees_with_its_description_passes() {
        for side in ["a", "b"] {
            let (objects, s) = checked("agrees", &copies(), side);
            let lines = check_description(&objects, s, profile::default()).unwrap();
            assert_eq!(lines[0], "the copy's own description: 1 block(s), every placed object's segment named");
            let byte = if side == "b" { "01" } else { "00" };
            assert!(lines[1].contains(&format!("nucleus block in 80900702 +0x15c00: side byte {byte} (checked)")), "{}", lines[1]);
        }
    }

    #[test]
    fn a_copy_whose_nucleus_block_names_the_other_side_is_refused() {
        let (objects, side) = checked("otherside", &copies_of(a_vector(), vector(0, Some(&[0x9B, 0x92, 0x80]), &TABLE), 0x2000), "b");
        let e = disagrees(&objects, side);
        assert!(e.contains("says side 00 (A), and the B copy was placed (side 01)"), "{e}");
        // a side byte that is neither side's
        let (objects, side) = checked("noside", &copies_of(vector(7, Some(&[0x9A, 0x91]), &TABLE), b_vector(), 0x2000), "a");
        assert!(disagrees(&objects, side).contains("says side 07 (no side)"));
    }

    #[test]
    fn a_copy_placing_an_object_from_a_segment_no_block_names_is_refused() {
        let (objects, side) = checked("stray", &copies_of(vector(0, Some(&[0x9A, 0x80]), &TABLE), b_vector(), 0x2000), "a");
        let e = disagrees(&objects, side);
        assert!(e.contains("name segments 80 9a, and the copy placed 80900701 from segment 0x91"), "{e}");
    }

    #[test]
    fn a_segment_a_service_blocks_entry_maps_counts_as_named() {
        let (mut objects, side) = checked("service", &copies_of(vector(0, Some(&[0x9A, 0x80]), &TABLE), b_vector(), 0x2000), "a");
        let mut service = vec![0u8; 0x1000];
        block(&mut service, 0x200, "service", 0xF2, &[0xFE], &[0x91], None);
        objects.push(("80900801".to_string(), None, Rc::new(service)));
        let lines = check_description(&objects, side, profile::default()).unwrap();
        // the service block's side byte is reported, not checked
        assert!(lines[2].contains("service block in 80900801 +0x200: side byte f2, segments fe, entries in 91"), "{}", lines[2]);
    }

    #[test]
    fn a_copy_without_a_nucleus_block_is_refused() {
        let (objects, side) = checked("nonucleus", &copies_of(vector(0, None, &TABLE), b_vector(), 0x2000), "a");
        assert!(disagrees(&objects, side).contains("carries 0 nucleus description block(s) (none)"));
    }

    #[test]
    fn a_copy_with_two_nucleus_blocks_is_refused() {
        let mut v = a_vector();
        block(&mut v, NUCLEUS_AT + 0x1000, "nucleus", 0, &[0x9A, 0x91], &[], None);
        let (objects, side) = checked("twonuclei", &copies_of(v, b_vector(), 0x2000), "a");
        assert!(disagrees(&objects, side).contains("carries 2 nucleus description block"));
    }

    #[test]
    fn a_nucleus_block_outside_the_vector_is_refused() {
        let mut nucleus = vec![0u8; 0x1000];
        block(&mut nucleus, 0, "nucleus", 0, &[0x91], &[], None);
        let objects = vec![(VECTOR.to_string(), Some(0x9A), Rc::new(vec![0u8; 0x1000])), (NUCLEUS.to_string(), Some(0x91), Rc::new(nucleus))];
        let e = disagrees(&objects, Side::A);
        assert!(e.contains("80900701 +0x0), and its vector"), "{e}");
    }

    #[test]
    fn a_block_counting_more_entries_than_a_block_holds_is_refused() {
        let max = sd().entries_max as u32;
        let mut v = vec![0u8; 0x20000];
        block(&mut v, NUCLEUS_AT, "nucleus", 0, &[0x9A], &[], Some(max + 1));
        let e = disagrees(&[(VECTOR.to_string(), Some(0x9A), Rc::new(v))], Side::A);
        assert!(e.contains(&format!("counts {} entries, more than a block holds", max + 1)), "{e}");
    }

    #[test]
    fn a_block_cut_short_by_the_end_of_its_object_is_refused() {
        let mut v = vec![0u8; 0x1000];
        let eye = &sd().eyecatchers[0].1;
        v[0x1000 - eye.len()..].copy_from_slice(eye);
        let e = disagrees(&[(VECTOR.to_string(), Some(0x9A), Rc::new(v))], Side::A);
        assert!(e.contains("is cut short by the end of the object"), "{e}");
    }

    #[test]
    fn eyecatchers_are_found_wherever_they_are_and_each_once() {
        assert_eq!(find_all(b"xxabcabcxabc", b"abc"), [2, 5, 9]);
        assert_eq!(find_all(b"aaaa", b"aa"), [0, 2]);
        assert!(find_all(b"ab", b"abc").is_empty());
    }

    // ---- where the placed code executes -------------------------------------------------------

    const HI: u64 = 0xFFFF_FFFF_0000_0000;
    const HV: u64 = 0x8000_0000_0000_0000;

    /// A description block of `kind` whose entries are (mask, real, size, segment, offset).
    fn mapped_block(kind: &str, entries: &[(u8, u32, u32, u8, u32)]) -> Vec<u8> {
        let sd = sd();
        let mut buf = vec![0u8; sd.entries + sd.entry_length * entries.len()];
        block(&mut buf, 0, kind, 0, &[0x9A], &[], Some(entries.len() as u32));
        for (i, (mask, real, size, seg, off)) in entries.iter().enumerate() {
            let at = sd.entries + sd.entry_length * i;
            buf[at + sd.entry_mask] = *mask;
            buf[at + sd.entry_real..at + sd.entry_real + 4].copy_from_slice(&real.to_be_bytes());
            buf[at + sd.entry_segment..at + sd.entry_segment + 4].copy_from_slice(&((*seg as u32) << 24 | off).to_be_bytes());
            buf[at + sd.entry_size..at + sd.entry_size + 4].copy_from_slice(&size.to_be_bytes());
        }
        buf
    }

    fn mapped_objects() -> Vec<Placed> {
        let nucleus = mapped_block(
            "nucleus",
            &[
                (0x0F, 0x0, 0x10000, 0x00, 0x0),         // unsegmented: 80000000_00000000
                (0x0F, 0x20000, 0x8000, 0xFF, 0x0),      // ffffffff_ff000000
                (0x0F, 0x28000, 0x8000, 0x80, 0x28000),  // ffffffff_80028000
                (0x0F, 0x40000, 0x10000, 0x81, 0x1000),  // a second object: ffffffff_81001000
                (0x0F, 0x900000, 0x1000, 0x82, 0x0),     // storage no object holds
            ],
        );
        let service = mapped_block("service", &[(0x01, 0x30000, 0x8000, 0xF2, 0x1000)]);
        let mut vector = vec![0u8; 0x20000];
        vector[0x15C00..0x15C00 + nucleus.len()].copy_from_slice(&nucleus);
        vector[0x15F00..0x15F00 + service.len()].copy_from_slice(&service); // the same block twice
        let mut svc = vec![0u8; 0x8000];
        svc[0x6000..0x6000 + service.len()].copy_from_slice(&service);
        vec![
            (VECTOR.to_string(), Some(0x9A), Rc::new(vector)),
            (NUCLEUS.to_string(), Some(0x91), Rc::new(vec![0u8; 0x10000])),
            ("80900801".to_string(), Some(0xF2), Rc::new(svc)),
            ("80900799".to_string(), Some(0x71), Rc::new(vec![0u8; 0x10000])),
        ]
    }

    fn mapped_placement() -> Vec<(String, u64, u64)> {
        [(VECTOR, 0x0, 0x20000), (NUCLEUS, 0x20000, 0x10000), ("80900801", 0x30000, 0x8000), ("80900799", 0x40000, 0x10000)]
            .iter()
            .map(|(o, b, s)| (o.to_string(), *b, *s))
            .collect()
    }

    fn mapped_forms() -> Vec<Form> {
        execution_forms(&description_blocks(&mapped_objects(), profile::default()).unwrap(), &mapped_placement())
    }

    fn form(lo: u64, hi: u64, base: u64, object: &str, ea: u64) -> Form {
        Form { lo, hi, base, object: object.to_string(), ea }
    }

    #[test]
    fn every_entry_gives_its_runs_base_and_effective_address() {
        assert_eq!(
            mapped_forms(),
            [
                form(0x0, 0x10000, 0x0, VECTOR, HV),
                form(0x20000, 0x28000, 0xFEFE_0000, NUCLEUS, HI | 0xFF00_0000),
                form(0x28000, 0x30000, 0x8000_0000, NUCLEUS, HI | 0x8002_8000),
                form(0x40000, 0x50000, 0x80FC_1000, "80900799", HI | 0x8100_1000),
                form(0x30000, 0x38000, 0xF1FD_1000, "80900801", HI | 0xF200_1000),
            ]
        );
    }

    #[test]
    fn a_mapping_of_storage_no_object_holds_is_left_out() {
        assert!(mapped_forms().iter().all(|f| f.lo != 0x90_0000));
    }

    #[test]
    fn the_entries_are_read_from_the_block() {
        let blocks = description_blocks(&mapped_objects(), profile::default()).unwrap();
        let nucleus = blocks.iter().find(|b| b.kind == "nucleus").unwrap();
        assert_eq!(nucleus.mapped, [0x00, 0xFF, 0x80, 0x81, 0x82]);
        assert_eq!(nucleus.entries[3], Mapping { mask: 0x0F, real: 0x40000, size: 0x10000, segment: 0x81, ea: HI | 0x8100_1000 });
    }

    // ---- the code the link loader pages in

    /// An extent's size code: 1 MB.
    const ONE_MB: u8 = 0xD8;

    /// A function's descriptor naming `entry`: the header, the entry, the name.
    fn descriptor(name: &str, entry: u64) -> Vec<u8> {
        let desc = crate::symbols::Descriptor::from_profile(profile::default()).unwrap();
        let mut d = vec![0u8; desc.name];
        d[..desc.header.len()].copy_from_slice(&desc.header);
        d[desc.entry..desc.entry + 8].copy_from_slice(&entry.to_be_bytes());
        d.extend(ebcdic::cp037_encode(name).unwrap());
        d.push(0);
        d
    }

    /// Write `pages` ((segment, offset) -> bytes) where the static directory of `extents` keeps
    /// them.
    fn write_segments(path: &Path, extents: &[(u64, u64, u8)], pages: &[((u64, u64), Vec<u8>)]) {
        let mut fh = std::fs::OpenOptions::new().write(true).open(path).unwrap();
        for ((seg, off), data) in pages {
            super::testing::write_page(&mut fh, super::testing::page_of(extents, *seg, *off).unwrap(), data);
        }
    }

    const WORDS: [u32; 3] = [0x3C40_F112, 0x6000_0000, 0x4E80_0020];

    fn words(n: usize) -> Vec<u8> {
        WORDS[..n].iter().flat_map(|w| w.to_be_bytes()).collect()
    }

    /// A load source with linked code in segments c5 and c6 (both in the linked range) and d1
    /// (outside it): two functions named fn, in c5 and c6, their descriptors in c6; another fn in
    /// d1; and the name once more in c5 with no descriptor header before it.
    fn linked(tag: &str) -> PathBuf {
        let mut x = extents(&BASES);
        x.extend([(0xC500, 0x1000, ONE_MB), (0xC600, 0x1200, ONE_MB), (0xD100, 0x1400, ONE_MB)]);
        let path = disk(tag, &copies(), &Options { extents: Some(x.clone()), ..Options::default() });
        let mark = crate::symbols::Descriptor::from_profile(profile::default()).unwrap().traceback_mark;
        let mut no_header = [words(3), mark.clone(), vec![0; 0x40], vec![0xff; 0x38]].concat();
        no_header.extend(ebcdic::cp037_encode("fn").unwrap());
        no_header.push(0);
        let descriptors = [
            descriptor("fn", 0xFFFF_FFFF_C500_1000),
            vec![0; 8],
            descriptor("fn", 0xFFFF_FFFF_C600_3000),
            vec![0; 8],
            descriptor("fnx", 0xFFFF_FFFF_C600_3000),
        ]
        .concat();
        let pages = [
            ((0xC5, 0x1000), no_header),
            ((0xC6, 0x2000), descriptors),
            ((0xC6, 0x3000), [words(2), mark.clone()].concat()),
            ((0xD1, 0x1000), descriptor("fn", 0xFFFF_FFFF_D100_2000)),
            ((0xD1, 0x2000), [words(3), mark].concat()),
        ];
        write_segments(&path, &x, &pages);
        path
    }

    #[test]
    fn linked_functions_are_found_by_their_descriptors_in_the_linked_segments() {
        let p = profile::default();
        let range = p.layout("load_source").unwrap().ints("linked_code_segments").unwrap();
        assert!(range[0] <= 0xC5 && 0xC6 <= range[1] && range[1] < 0xD1, "{range:x?}");
        let path = linked("linked");
        let (directory, _) = static_directory(&path, p).unwrap();
        let got = linked_functions(&path, &directory, "fn", p).unwrap();
        assert_eq!(got, [(0xFFFF_FFFF_C500_1000, words(3)), (0xFFFF_FFFF_C600_3000, words(2))]);
        assert!(linked_functions(&path, &directory, "gone", p).unwrap().is_empty());
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn a_linked_function_is_found_by_a_descriptor_of_any_format_version_but_zero() {
        let p = profile::default();
        let desc = crate::symbols::Descriptor::from_profile(p).unwrap();
        let mut x = extents(&BASES);
        x.push((0xC500, 0x1000, ONE_MB));
        for (version, found) in [(2u8, true), (0, false)] {
            let path = disk("format", &copies(), &Options { extents: Some(x.clone()), ..Options::default() });
            let mut d = descriptor("fn", 0xFFFF_FFFF_C500_2000);
            d[desc.format] = version;
            write_segments(&path, &x, &[((0xC5, 0x1000), d), ((0xC5, 0x2000), [words(3), desc.traceback_mark.clone()].concat())]);
            let (directory, _) = static_directory(&path, p).unwrap();
            let got = linked_functions(&path, &directory, "fn", p).unwrap();
            std::fs::remove_file(path).unwrap();
            let want = if found { vec![(0xFFFF_FFFF_C500_2000, words(3))] } else { Vec::new() };
            assert_eq!(got, want, "format {version}");
        }
    }

    #[test]
    fn a_linked_function_with_no_traceback_marker_after_it_is_refused() {
        let p = profile::default();
        let mut x = extents(&BASES);
        x.push((0xC500, 0x1000, ONE_MB));
        let path = disk("nomark", &copies(), &Options { extents: Some(x.clone()), ..Options::default() });
        write_segments(&path, &x, &[((0xC5, 0x1000), descriptor("fn", 0xFFFF_FFFF_C500_2000)), ((0xC5, 0x2000), words(3))]);
        let (directory, _) = static_directory(&path, p).unwrap();
        let e = linked_functions(&path, &directory, "fn", p).unwrap_err();
        assert_eq!(e.message, "the function fn at 0xffffffffc5002000 has no traceback marker after it");
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn a_segment_is_read_extent_by_extent_with_zeros_between() {
        let p = profile::default();
        let mut x = extents(&BASES);
        x.extend([(0xC500, 0x1000, ONE_MB), (0xC520, 0x1200, ONE_MB)]);
        let path = disk("segment", &copies(), &Options { extents: Some(x.clone()), ..Options::default() });
        write_segments(&path, &x, &[((0xC5, 0x20_0000), vec![0x11; 16])]);
        let (directory, _) = static_directory(&path, p).unwrap();
        let data = segment_bytes(&path, &directory, 0xC5, p).unwrap();
        assert_eq!(data.len(), 0x30_0000);
        assert_eq!(data[0x20_0000..0x20_0010], [0x11; 16]);
        assert!(data[0x10_0000..0x20_0000].iter().all(|b| *b == 0));
        assert!(segment_bytes(&path, &directory, 0xC7, p).unwrap_err().message.contains("segment 0xc7 is not in the static directory"));
        std::fs::remove_file(path).unwrap();
    }
}
