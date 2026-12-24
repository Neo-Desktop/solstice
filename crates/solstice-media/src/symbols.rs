//! The placed image's function names, read from the image itself.
//!
//! Every function in the load source's objects is followed by a traceback record: a four-byte
//! EBCDIC marker, and at +8 a pointer to a descriptor (in the same object or another) whose
//! trailing EBCDIC string is the function's name.  A function runs from the end of the previous
//! record (past any no-op padding) to its own record.  [`FunctionTable::build`] reads one
//! object's records; the table is keyed by the object's load address and is a function of its
//! bytes, so it may be kept in a cache under the bytes' SHA-256.
//!
//! [`PlacedSymbols`] is the machine's symbol service over the objects a run placed: function
//! ranges by name prefix as real addresses, a name for a real address, and every effective
//! address an instruction may execute under -- read from the placed copy's own map of effective
//! to real addresses, its description blocks' entries ([`crate::loadsource::execution_forms`]).

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use solstice_formats::{ebcdic, sha256};

use crate::loadsource::Form;
use crate::medium::{covering, MediumError, Obj, ObjectDirectory};
use crate::profile::{self, PlacedImage, Profile};

/// How a function's descriptor and its traceback record are laid out (`[image.symbols]`): the
/// descriptor's header, its byte at `format` the descriptor's format version, the function's
/// entry (a doubleword whose high word is ffffffff) at `entry` and its name (an EBCDIC
/// identifier) at `name`; the record's marker (EBCDIC).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Descriptor {
    pub header: Vec<u8>,
    pub format: usize,
    pub entry: usize,
    pub name: usize,
    pub traceback_mark: Vec<u8>,
}

impl Descriptor {
    pub fn from_profile(profile: &Profile) -> Result<Descriptor, MediumError> {
        let lay = profile.layout("symbols")?;
        let mark = lay.text("traceback_mark")?;
        let header: Vec<u8> = lay.ints("descriptor_header")?.iter().map(|b| *b as u8).collect();
        let format = lay.int("descriptor_format")? as usize;
        if format >= header.len() {
            return Err(MediumError::not_on_the_load_source(format!(
                "the role table's descriptor_format {format:#x} is not a byte of descriptor_header {header:x?}"
            )));
        }
        Ok(Descriptor {
            header,
            format,
            entry: lay.int("descriptor_entry")? as usize,
            name: lay.int("descriptor_name")? as usize,
            traceback_mark: ebcdic::cp037_encode(mark)
                .map_err(|c| MediumError::not_on_the_load_source(format!("the role table's traceback_mark {mark:?} has {c:?}")))?,
        })
    }

    /// The bytes, from and to (offsets of the object holding it), a descriptor a traceback
    /// record's pointer at `at` lands on is looked for in: what [`Descriptor::names`] reads.
    pub(crate) fn around(&self, at: u64) -> (u64, u64) {
        (at.saturating_sub(0x20) & !7, at + 0x40 + (self.name.max(self.entry + 8) + 8) as u64)
    }

    /// Whether a descriptor near `at` in `data` (at most [`Descriptor::around`] it) names a
    /// function whose entry is in `span` (the low 24 bits of the first and last instruction
    /// addresses of the function the record closes).
    pub(crate) fn names(&self, data: &[u8], at: usize, span: (u64, u64)) -> bool {
        FunctionTable::descriptor_name(data, at, Some(span), self).is_some()
    }

    /// The format version of the descriptor whose header is at `d` of `data`: the header's
    /// byte at `format`, which is not zero, the header's other bytes as declared.  `None`: no
    /// descriptor's header is there.  Every version is read with the one layout.
    pub(crate) fn format_at(&self, data: &[u8], d: usize) -> Option<u8> {
        let head = data.get(d..d + self.header.len())?;
        let version = head[self.format];
        let rest = head.iter().zip(&self.header).enumerate().all(|(i, (b, want))| i == self.format || b == want);
        (version != 0 && rest).then_some(version)
    }
}

/// What a table's names were read from: per format version, how many descriptors named their
/// function, and how many functions were named without one (by the last identifier after the
/// record's pointer).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Formats {
    pub versions: BTreeMap<u8, usize>,
    pub without: usize,
}

impl Formats {
    /// `other`'s counts added to these.
    pub fn add(&mut self, other: &Formats) {
        for (v, n) in &other.versions {
            *self.versions.entry(*v).or_insert(0) += n;
        }
        self.without += other.without;
    }

    /// "format 1 x N, format 2 x M", then "; K named without one" when any were: what an IPL
    /// says of the tables it built.
    pub fn line(&self) -> String {
        let mut out = if self.versions.is_empty() {
            "none".to_string()
        } else {
            self.versions.iter().map(|(v, n)| format!("format {v} x {n}")).collect::<Vec<_>>().join(", ")
        };
        if self.without > 0 {
            out.push_str(&format!("; {} named without one", self.without));
        }
        out
    }

    /// The cache file's line for these counts.
    fn cache_line(&self) -> String {
        let mut out = "# descriptors".to_string();
        for (v, n) in &self.versions {
            out.push_str(&format!(" {v}={n}"));
        }
        out.push_str(&format!(" none={}", self.without));
        out
    }

    /// The counts a cache file's line keeps, or `None` when the line is not one.
    fn parse(line: &str) -> Option<Formats> {
        let mut f = Formats::default();
        for kv in line.strip_prefix("# descriptors")?.split_whitespace() {
            let (k, v) = kv.split_once('=')?;
            let n: usize = v.parse().ok()?;
            match k {
                "none" => f.without = n,
                _ => *f.versions.entry(k.parse().ok()?).or_insert(0) += n,
            }
        }
        Some(f)
    }
}
const NOP: [u8; 4] = [0x60, 0x00, 0x00, 0x00];
/// The sign-extended high word.
const HI: u64 = 0xFFFF_FFFF_0000_0000;
/// The high bit set: the same address, the 1 << 63 form.
const HV: u64 = 0x8000_0000_0000_0000;
const M32: u64 = 0xFFFF_FFFF;

/// A byte of an identifier: an EBCDIC letter, digit or underscore.
fn name_byte(c: u8) -> bool {
    (0x81..=0xA9).contains(&c) || (0xC1..=0xE9).contains(&c) || c == 0x6D || (0xF0..=0xF9).contains(&c)
}

fn be32(b: &[u8], at: usize) -> u64 {
    u32::from_be_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]]) as u64
}

/// One function of an object: its extent by load address (the end exclusive) and its name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    pub start: u64,
    pub end: u64,
    pub name: String,
}

/// One object's functions by load address, in address order, and what their names were read
/// from.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FunctionTable {
    pub rows: Vec<Row>,
    pub formats: Formats,
}

impl FunctionTable {
    pub fn len(&self) -> usize {
        self.rows.len()
    }

    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    /// The function `addr` is in.
    pub fn lookup(&self, addr: u64) -> Option<&Row> {
        let i = self.rows.partition_point(|r| r.start <= addr).checked_sub(1)?;
        let row = &self.rows[i];
        (addr < row.end).then_some(row)
    }

    /// The format version and the name of a function's descriptor, or `None`.  A descriptor
    /// opens with its header (of any format version, [`Descriptor::format_at`]), names its
    /// function's entry (the low 24 bits of the address at `entry`) and carries the function's
    /// name at `name` as an EBCDIC identifier; a traceback record's pointer lands on or a few
    /// words before it (an image relinked by a fix keeps its descriptors where the original
    /// link put them), so the descriptor is found from the pointer by its header and its entry.
    fn descriptor_name(data: &[u8], at: usize, entry: Option<(u64, u64)>, desc: &Descriptor) -> Option<(u8, String)> {
        let room = desc.name.max(desc.entry + 8) + 8;
        if data.len() < room {
            return None;
        }
        let lo = at.saturating_sub(0x20) & !7;
        let hi = (data.len() - room).min(at + 0x40);
        let mut d = lo;
        while d <= hi {
            let here = d;
            d += 8;
            let e = here + desc.entry;
            let Some(version) = desc.format_at(data, here) else { continue };
            if data[e..e + 4] != [0xff; 4] {
                continue;
            }
            let addr = be32(data, e + 4) & 0xFF_FFFF;
            if let Some((first, last)) = entry {
                if !(first <= addr && addr <= last) {
                    continue;
                }
            }
            let name = here + desc.name;
            let mut j = name;
            while j < data.len() && name_byte(data[j]) {
                j += 1;
            }
            return (j - name >= 5).then(|| (version, ebcdic::cp037_decode(&data[name..j])));
        }
        None
    }

    /// descriptor address -> the name it carries, for the descriptors an object of `objs`
    /// covers, and the counts of what they were read from.  `spans` gives, per descriptor
    /// address, the low 24 bits of the function's first and last instruction addresses; a
    /// descriptor that names its function is read directly, any other by the last identifier
    /// before the next descriptor.
    fn names(
        directory: &dyn ObjectDirectory, descriptors: &BTreeSet<u64>, spans: &HashMap<u64, (u64, u64)>, desc: &Descriptor,
    ) -> Result<(HashMap<u64, String>, Formats), MediumError> {
        let mut by_obj: BTreeMap<&str, (&Obj, Vec<u64>)> = BTreeMap::new();
        for p in descriptors {
            if let Some(o) = directory.covering(*p) {
                by_obj.entry(o.obj_id.as_str()).or_insert_with(|| (o, Vec::new())).1.push(*p);
            }
        }
        let mut names = HashMap::new();
        let mut formats = Formats::default();
        for (o, plist) in by_obj.values() {
            let data = directory.read(o)?;
            let base = o.load_addr;
            for (i, p) in plist.iter().enumerate() {
                let a = (p - base) as usize;
                if a >= data.len() {
                    continue;
                }
                if let Some((version, direct)) = Self::descriptor_name(&data, a, spans.get(p).copied(), desc) {
                    *formats.versions.entry(version).or_insert(0) += 1;
                    names.insert(*p, direct.trim_start_matches('v').to_string());
                    continue;
                }
                let next = plist.get(i + 1).copied().unwrap_or(p + 0x200);
                let b = (next.min(p + 0x400) - base) as usize;
                if b > data.len() {
                    continue;
                }
                let mut last = None;
                let mut j = a;
                while j < b {
                    if name_byte(data[j]) {
                        let st = j;
                        while j < b && name_byte(data[j]) {
                            j += 1;
                        }
                        if j - st >= 5 {
                            last = Some((st, j));
                        }
                    } else {
                        j += 1;
                    }
                }
                if let Some((st, en)) = last {
                    formats.without += 1;
                    names.insert(*p, ebcdic::cp037_decode(&data[st..en]).trim_start_matches('v').to_string());
                }
            }
        }
        Ok((names, formats))
    }

    /// The table of object `o` of `directory` (which reads objects and finds the object covering
    /// a load address).
    pub fn build(directory: &dyn ObjectDirectory, o: &Obj) -> Result<FunctionTable, MediumError> {
        let desc = Descriptor::from_profile(profile::default())?;
        let recs = traceback_records(&directory.read(o)?, &desc);
        Self::from_records(directory, o, &recs, &desc)
    }

    /// The table of `o` from its traceback records `recs`.
    fn from_records(directory: &dyn ObjectDirectory, o: &Obj, recs: &[(usize, u64)], desc: &Descriptor) -> Result<FunctionTable, MediumError> {
        if recs.is_empty() {
            return Ok(FunctionTable::default());
        }
        let data = directory.read(o)?;
        let spans = spans(o, recs);
        let descriptors: BTreeSet<u64> = recs.iter().map(|(_, p)| *p).collect();
        let (names, formats) = Self::names(directory, &descriptors, &spans, desc)?;
        let mut rows = Vec::new();
        let mut prev_end = 0usize;
        for (h, p) in recs {
            let mut start = prev_end;
            while start < *h && data.get(start..start + 4) == Some(&NOP[..]) {
                start += 4;
            }
            if let Some(name) = names.get(p).filter(|n| !n.is_empty()) {
                if start < *h {
                    rows.push(Row { start: o.load_addr + start as u64, end: o.load_addr + *h as u64, name: name.clone() });
                }
            }
            prev_end = h + 12;
        }
        Ok(FunctionTable { rows, formats })
    }

    /// Where the directory's cache keeps the table of `o`: named by the object, its load address
    /// and the SHA-256 of its bytes.
    pub fn cache_path(directory: &dyn ObjectDirectory, o: &Obj) -> Result<Option<PathBuf>, MediumError> {
        let Some(dir) = directory.cache_dir() else { return Ok(None) };
        let sha = sha256::hex_digest(&directory.read(o)?);
        Ok(Some(dir.join(format!("{}_{:08x}_{sha}_symbols.tsv", o.obj_id, o.load_addr))))
    }

    /// The table of `o`, from the directory's cache when it holds one, else built (and kept
    /// there).
    pub fn load(directory: &dyn ObjectDirectory, o: &Obj) -> Result<FunctionTable, MediumError> {
        if let Some(tab) = Self::cached(directory, o)? {
            return Ok(tab);
        }
        let tab = Self::build(directory, o)?;
        Self::kept(directory, o, tab)
    }

    /// The table of `o` the directory's cache holds.
    fn cached(directory: &dyn ObjectDirectory, o: &Obj) -> Result<Option<FunctionTable>, MediumError> {
        let path = Self::cache_path(directory, o)?;
        Ok(path.as_deref().and_then(|p| std::fs::read_to_string(p).ok()).and_then(|text| Self::parse(&text)))
    }

    /// `tab`, the table built of `o`, kept in the directory's cache.
    fn kept(directory: &dyn ObjectDirectory, o: &Obj, tab: FunctionTable) -> Result<FunctionTable, MediumError> {
        if let Some(path) = Self::cache_path(directory, o)?.filter(|_| !tab.is_empty()) {
            // a cache that cannot be written is not an error: the table is built again next time
            let _ = Self::keep(&tab, &path, &o.obj_id);
        }
        Ok(tab)
    }

    /// A cached table's rows and counts, or `None` when the file is not one (a file without the
    /// counts was kept by a reader of fewer descriptors, and is built again).
    fn parse(text: &str) -> Option<FunctionTable> {
        let formats = text.lines().find_map(Formats::parse)?;
        let mut rows = Vec::new();
        for line in text.lines().filter(|l| !l.starts_with('#')) {
            let mut parts = line.splitn(3, '\t');
            let start = u64::from_str_radix(parts.next()?, 16).ok()?;
            let end = u64::from_str_radix(parts.next()?, 16).ok()?;
            rows.push(Row { start, end, name: parts.next()?.to_string() });
        }
        Some(FunctionTable { rows, formats })
    }

    fn keep(tab: &FunctionTable, path: &Path, obj_id: &str) -> std::io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let mut text = format!("# start\tend\tname  (from the traceback records in {obj_id})\n{}\n", tab.formats.cache_line());
        for r in &tab.rows {
            text.push_str(&format!("{:08x}\t{:08x}\t{}\n", r.start, r.end, r.name));
        }
        let tmp = PathBuf::from(format!("{}.tmp{}", path.display(), std::process::id()));
        std::fs::write(&tmp, text)?;
        std::fs::rename(&tmp, path)
    }
}

/// Descriptor pointer -> the low 24 bits of the first and last instruction addresses of the
/// function its record (of `recs`, object `o`'s) closes.
fn spans(o: &Obj, recs: &[(usize, u64)]) -> HashMap<u64, (u64, u64)> {
    let mut spans = HashMap::new();
    let mut prev_end = 0usize;
    for (h, p) in recs {
        spans.insert(*p, ((o.load_addr + prev_end as u64) & 0xFF_FFFF, (o.load_addr + *h as u64) & 0xFF_FFFF));
        prev_end = h + 12;
    }
    spans
}

/// (offset of the record, the descriptor pointer it carries) of every traceback record in `data`;
/// a marker is looked for again only past the last one found.
pub(crate) fn traceback_records(data: &[u8], desc: &Descriptor) -> Vec<(usize, u64)> {
    let mut recs = Vec::new();
    let mut at = 0;
    while at + 4 <= data.len() {
        if data[at..at + 4] != desc.traceback_mark[..] {
            at += 1;
            continue;
        }
        if at + 12 > data.len() {
            break;
        }
        recs.push((at, be32(data, at + 8)));
        at += 4;
    }
    recs
}

/// A set of object copies keyed by load address: what [`FunctionTable::build`] reads when the
/// objects are a load-source copy rather than the disc's directory.
pub struct CopyDirectory {
    objs: Vec<Obj>,
    data: HashMap<String, Rc<Vec<u8>>>,
    cache_dir: Option<PathBuf>,
}

impl CopyDirectory {
    /// `copies` is (object id, load address, bytes).
    pub fn new(copies: Vec<(String, u64, Vec<u8>)>, cache_dir: Option<&Path>) -> CopyDirectory {
        let mut objs = Vec::new();
        let mut data = HashMap::new();
        for (oid, load_addr, bytes) in copies {
            // a copy's table is keyed by the address it was given, whatever its width
            objs.push(Obj {
                obj_id: oid.clone(),
                byte_off: 0,
                byte_len: bytes.len() as u64,
                load_addr,
                compressed: false,
                date: String::new(),
                time: String::new(),
            });
            data.insert(oid, Rc::new(bytes));
        }
        CopyDirectory { objs, data, cache_dir: cache_dir.map(Path::to_path_buf) }
    }

    /// The same copies, then `more` (read for the names of the descriptors they hold, after
    /// every copy here, so [`ObjectDirectory::objects`] still opens with these).
    fn with_names_from(mut self, more: Vec<(String, u64, Vec<u8>)>) -> CopyDirectory {
        let CopyDirectory { objs, data, .. } = CopyDirectory::new(more, None);
        self.objs.extend(objs);
        self.data.extend(data);
        self
    }
}

impl ObjectDirectory for CopyDirectory {
    fn objects(&self) -> &[Obj] {
        &self.objs
    }

    fn cache_dir(&self) -> Option<&Path> {
        self.cache_dir.as_deref()
    }

    fn describe(&self) -> String {
        format!("{} object copies", self.objs.len())
    }

    fn covering(&self, addr: u64) -> Option<&Obj> {
        covering(&self.objs, addr)
    }

    fn read(&self, o: &Obj) -> Result<Rc<Vec<u8>>, MediumError> {
        match self.data.get(&o.obj_id) {
            Some(data) => Ok(data.clone()),
            None => Err(MediumError::medium(format!("no copy of object {}", o.obj_id))),
        }
    }
}

/// (object id, its function table, its load address) of load-source copies; `copies` is
/// (object id, load address, bytes), from `directory`'s [`ObjectDirectory::copies`].  A
/// descriptor no copy holds is read where `directory` keeps it
/// ([`ObjectDirectory::descriptor_copies`]), for its name only: that object has no table.  Each
/// copy's traceback records are read once, and not at all when the cache holds its table.
pub fn copy_tables(
    directory: &dyn ObjectDirectory, copies: Vec<(String, u64, Vec<u8>)>, cache_dir: Option<&Path>,
) -> Result<Vec<(String, FunctionTable, u64)>, MediumError> {
    let desc = Descriptor::from_profile(profile::default())?;
    let placed = CopyDirectory::new(copies, cache_dir);
    // per copy: its cached table, or its records
    let mut tables = Vec::new();
    let mut wanted = BTreeMap::new();
    for o in placed.objects() {
        if let Some(tab) = FunctionTable::cached(&placed, o)? {
            tables.push(Ok(tab));
            continue;
        }
        let recs = traceback_records(&placed.read(o)?, &desc);
        wanted.extend(spans(o, &recs).into_iter().filter(|(p, _)| placed.covering(*p).is_none()));
        tables.push(Err(recs));
    }
    let more = if wanted.is_empty() { Vec::new() } else { directory.descriptor_copies(&wanted)? };
    let names = placed.with_names_from(more);
    let mut out = Vec::new();
    for (o, tab) in names.objects().iter().zip(tables) {
        let tab = match tab {
            Ok(tab) => tab,
            Err(recs) => FunctionTable::kept(&names, o, FunctionTable::from_records(&names, o, &recs, &desc)?)?,
        };
        out.push((o.obj_id.clone(), tab, o.load_addr));
    }
    Ok(out)
}

/// One placed object, as the symbol service sees it.
#[derive(Clone, Debug)]
pub struct PlacedTable {
    pub real_base: u64,
    pub real_end: u64,
    pub table: FunctionTable,
    pub load_addr: u64,
    pub obj_id: String,
}

impl PlacedTable {
    /// The real address of the load address `addr` of this object.
    fn real(&self, addr: u64) -> u64 {
        addr.wrapping_sub(self.load_addr).wrapping_add(self.real_base)
    }

    /// The load address of the real address `real` of this object.
    fn load(&self, real: u64) -> u64 {
        real.wrapping_sub(self.real_base).wrapping_add(self.load_addr)
    }
}

/// The reader of main store a [`PlacedSymbols`] is handed where it reads: `n` bytes at a real
/// address.  Handed per call, not held: the names and ranges need no storage, and the
/// machine's storage is the machine's to lend.
pub type ReadReal<'a> = dyn Fn(u64, usize) -> Option<Vec<u8>> + 'a;

/// An effective address by its 16 MB segment and its offset in it: how code outside every
/// placed object is shown.
pub fn segment_form(ea: u64) -> String {
    format!("segment {:#x} +{:#x}", ea >> 24, ea & 0xFF_FFFF)
}

/// The symbol service over the objects a run placed.  The tables are in the placement's order.
///
/// An instruction at real `r` executes under `r + base` for the base of every run of the copy's
/// execution forms that holds it, first; then under the bases of the other runs of its object
/// (an object's code may be reached through any of its mappings' bases); and at its bare real
/// address.  Each 32-bit form is also reached sign-extended, with the high word 0 and with bit 0
/// set.
pub struct PlacedSymbols {
    tables: Vec<PlacedTable>,
    /// Indices of `tables`, by real base.
    sorted: Vec<usize>,
    /// (real lo, real hi, 32-bit base) of every mapped run.
    runs: Vec<(u64, u64, u64)>,
    /// Per table: the bases of the runs in its object, in the runs' order.
    object_bases: Vec<Vec<u64>>,
    /// Per table: its rows' indices in name order.
    by_prefix: Vec<Vec<usize>>,
    by_name: HashMap<String, u64>,
}

/// The placed symbols over main store as `read` reads it now: what the resolver searches
/// ([`PlacedImage`]).
pub struct InStore<'a> {
    symbols: &'a PlacedSymbols,
    read: &'a ReadReal<'a>,
}

impl PlacedImage for InStore<'_> {
    fn ranges(&self, prefix: &str) -> Vec<(u64, u64, Option<String>)> {
        self.symbols.ranges_with_objects(prefix)
    }

    fn read(&self, real: u64, n: usize) -> Option<Vec<u8>> {
        (self.read)(real, n)
    }
}

impl PlacedSymbols {
    /// The symbols over `tables`, executing as the copy's execution `forms` map them.
    pub fn new(tables: Vec<PlacedTable>, forms: &[Form]) -> PlacedSymbols {
        let runs: Vec<(u64, u64, u64)> = forms.iter().map(|f| (f.lo, f.hi, f.base)).collect();
        let object_bases = tables
            .iter()
            .map(|t| {
                let mut bases = Vec::new();
                for (lo, _, b) in &runs {
                    if t.real_base <= *lo && *lo < t.real_end && !bases.contains(b) {
                        bases.push(*b);
                    }
                }
                bases
            })
            .collect();
        let mut sorted: Vec<usize> = (0..tables.len()).collect();
        sorted.sort_by_key(|i| tables[*i].real_base);
        let by_prefix = tables
            .iter()
            .map(|t| {
                let mut order: Vec<usize> = (0..t.table.rows.len()).collect();
                order.sort_by(|a, b| t.table.rows[*a].name.cmp(&t.table.rows[*b].name));
                order
            })
            .collect();
        let mut by_name = HashMap::new();
        for t in &tables {
            for r in &t.table.rows {
                by_name.entry(r.name.clone()).or_insert_with(|| t.real(r.start));
            }
        }
        PlacedSymbols { tables, sorted, runs, object_bases, by_prefix, by_name }
    }

    /// The symbols over main store as `read` reads it: the resolver's placed image.
    pub fn in_store<'a>(&'a self, read: &'a ReadReal<'a>) -> InStore<'a> {
        InStore { symbols: self, read }
    }

    pub fn placed(&self) -> bool {
        !self.tables.is_empty()
    }

    pub fn tables(&self) -> &[PlacedTable] {
        &self.tables
    }

    // -- geometry ---------------------------------------------------------------------

    fn table_of_real(&self, real: u64) -> Option<&PlacedTable> {
        self.sorted.iter().map(|i| &self.tables[*i]).find(|t| t.real_base <= real && real < t.real_end)
    }

    fn index_of_real(&self, real: u64) -> Option<usize> {
        self.sorted.iter().copied().find(|i| self.tables[*i].real_base <= real && real < self.tables[*i].real_end)
    }

    /// The 32-bit bases the instruction placed at `real` executes under: the runs that hold it
    /// first, then its object's other runs', the bare real (0) last.
    pub fn bases(&self, real: u64) -> Vec<u64> {
        let Some(t) = self.index_of_real(real) else { return Vec::new() };
        let mut out: Vec<u64> = Vec::new();
        for b in self.runs.iter().filter(|(lo, hi, _)| *lo <= real && real < *hi).map(|r| r.2).chain(self.object_bases[t].iter().copied()) {
            if !out.contains(&b) {
                out.push(b);
            }
        }
        if !out.contains(&0) {
            out.push(0);
        }
        out
    }

    /// Every effective address the instruction at `real` may execute under.
    pub fn real_forms(&self, real: u64) -> Vec<u64> {
        let mut out = Vec::new();
        for b in self.bases(real) {
            let low = real.wrapping_add(b) & M32;
            for ea in [HI | low, low, HV | low] {
                if !out.contains(&ea) {
                    out.push(ea);
                }
            }
        }
        out
    }

    // -- names --------------------------------------------------------------------------

    /// Every function whose name starts with one of `prefixes`, as placed real ranges: objects
    /// in placement order, rows in address order, each once.
    pub fn real_ranges(&self, prefixes: &[&str]) -> Vec<(u64, u64)> {
        let mut out = Vec::new();
        for (t, order) in self.tables.iter().zip(&self.by_prefix) {
            let rows = &t.table.rows;
            let mut hit: BTreeSet<usize> = BTreeSet::new();
            for pfx in prefixes {
                let from = order.partition_point(|k| rows[*k].name.as_str() < *pfx);
                hit.extend(order[from..].iter().copied().take_while(|k| rows[*k].name.starts_with(pfx)));
            }
            out.extend(hit.into_iter().map(|k| (t.real(rows[k].start), t.real(rows[k].end))));
        }
        out
    }

    /// (lo, hi, object id) of every function whose name starts with `prefix`: what the image
    /// profile's resolver reads.
    pub fn ranges_with_objects(&self, prefix: &str) -> Vec<(u64, u64, Option<String>)> {
        self.real_ranges(&[prefix])
            .into_iter()
            .map(|(lo, hi)| (lo, hi, self.table_of_real(lo).map(|t| t.obj_id.clone())))
            .collect()
    }

    /// The name of the instruction placed at `real`: its function, and its offset in it when not
    /// zero.  It is what the image placed there, which the frame holds only until the system
    /// gives it to other code: where an effective address is in hand, [`PlacedSymbols::name_code`]
    /// names it truly.
    pub fn name_real(&self, real: u64) -> Option<String> {
        let t = self.table_of_real(real)?;
        let row = t.table.lookup(t.load(real))?;
        let off = real - t.real(row.start);
        Some(if off == 0 { row.name.clone() } else { format!("{}+{off:#x}", row.name) })
    }

    /// Where the function `real` is in begins.
    pub fn function_start(&self, real: u64) -> Option<u64> {
        let t = self.table_of_real(real)?;
        t.table.lookup(t.load(real)).map(|row| t.real(row.start))
    }

    /// The real address the effective address `ea` names: through the run whose mapping holds
    /// it, else through an object's other bases, else as a bare real address
    /// ([`PlacedSymbols::real_forms`]' inverse), when it is one.
    pub fn real_of_ea(&self, ea: u64) -> Option<u64> {
        let (low, hi) = (ea & M32, ea >> 32);
        if !matches!(hi, 0xFFFF_FFFF | 0x8000_0000 | 0) {
            return None;
        }
        for (lo, hi, b) in &self.runs {
            let r = low.wrapping_sub(*b) & M32;
            if *lo <= r && r < *hi {
                return Some(r);
            }
        }
        for i in &self.sorted {
            let t = &self.tables[*i];
            for b in self.object_bases[*i].iter().chain(&[0]) {
                let r = low.wrapping_sub(*b) & M32;
                if t.real_base <= r && r < t.real_end {
                    return Some(r);
                }
            }
        }
        None
    }

    /// Where the function the effective address `ea` is in begins, as an effective address
    /// of the same form: the code wherever it is paged, not the frame it was placed in.
    pub fn function_start_ea(&self, ea: u64) -> Option<u64> {
        let real = self.real_of_ea(ea)?;
        Some(ea.wrapping_sub(real - self.function_start(real)?))
    }

    /// The name of the instruction at the effective address `ea`.
    pub fn name(&self, ea: u64) -> Option<String> {
        self.name_real(self.real_of_ea(ea)?)
    }

    /// The code at the effective address `ea`, named through the address's own forms: its
    /// function (and offset) when `ea` is one an object's code executes under, else the address
    /// itself by its 16 MB segment ([`segment_form`]).  Never a name by the frame the
    /// instruction is fetched from: the system pages, and a frame that held an object's code
    /// when it was placed may hold another program's since.
    pub fn name_code(&self, ea: u64) -> String {
        self.name(ea).unwrap_or_else(|| segment_form(ea))
    }

    /// The primary effective address of the function `name`.
    pub fn resolve(&self, name: &str) -> Option<u64> {
        self.real_forms(*self.by_name.get(name)?).first().copied()
    }

    /// `name` or `name+0xoff` -> (real, every effective address it executes under).
    pub fn forms(&self, spec: &str) -> Option<(u64, Vec<u64>)> {
        let (base, off) = match spec.split_once('+') {
            Some((base, off)) => (base, Some(off)),
            None => (spec, None),
        };
        let mut r = *self.by_name.get(base.trim())?;
        if let Some(off) = off.map(str::trim).filter(|o| !o.is_empty()) {
            r += match off.strip_prefix("0x").or_else(|| off.strip_prefix("0X")) {
                Some(hex) => u64::from_str_radix(hex, 16).ok()?,
                None => off.parse().ok()?,
            };
        }
        Some((r, self.real_forms(r)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::medium::testing::temp_path;
    use crate::profile;

    const BLR: [u8; 4] = [0x4e, 0x80, 0x00, 0x20];

    fn name(text: &str) -> Vec<u8> {
        ebcdic::cp037_encode(text).unwrap()
    }

    /// A descriptor that names its function: the header, the entry at +8, the name at +0x38.
    fn descriptor(entry: u32, text: &str) -> Vec<u8> {
        let mut d = vec![0u8; 0x38];
        d[0] = 0x01;
        d[8..12].fill(0xff);
        d[12..16].copy_from_slice(&entry.to_be_bytes());
        d.extend_from_slice(&name(text));
        d.resize((d.len() + 1 + 7) & !7, 0);
        d
    }

    fn record(pointer: u32) -> Vec<u8> {
        let mut r = Descriptor::from_profile(profile::default()).unwrap().traceback_mark;
        r.extend_from_slice(&[0; 4]);
        r.extend_from_slice(&pointer.to_be_bytes());
        r
    }

    /// An object loaded at 0x1000: three functions and their records, then the descriptors.
    /// The first two descriptors name their functions; the third is found by the last
    /// identifier after its pointer.
    fn object() -> (Vec<u8>, u64) {
        let load = 0x1000u32;
        let desc = 0x100u32; // the descriptors' offset in the object
        let mut code = Vec::new();
        code.extend_from_slice(&[BLR, BLR].concat()); // 0x00..0x08  first
        code.extend_from_slice(&record(load + desc)); // 0x08..0x14
        code.extend_from_slice(&NOP); // 0x14        padding, not the function's
        code.extend_from_slice(&[BLR, BLR, BLR].concat()); // 0x18..0x24  second
        code.extend_from_slice(&record(load + desc + 0x48 - 8)); // 0x24..0x30, lands a doubleword early
        code.extend_from_slice(&BLR); // 0x30..0x34  third
        code.extend_from_slice(&record(load + desc + 0x90)); // 0x34..0x40
        code.extend_from_slice(&record(load + 0x4000)); // a record whose descriptor is nowhere
        code.resize(desc as usize, 0);
        code.extend_from_slice(&descriptor(load, "vfirstFn__Fv")); // +0x00, 0x48 long
        assert_eq!(code.len(), desc as usize + 0x48);
        code.extend_from_slice(&descriptor(load + 0x18, "secondFn__Fi")); // +0x48
        code.resize(desc as usize + 0x90, 0);
        code.extend_from_slice(&[0u8; 8]);
        code.extend_from_slice(&name("skip"));
        code.push(0);
        code.extend_from_slice(&name("thirdOne"));
        code.resize(desc as usize + 0x90 + 0x400, 0);
        (code, load as u64)
    }

    fn directory(cache: Option<&Path>) -> CopyDirectory {
        let (bytes, load) = object();
        CopyDirectory::new(vec![("80900701".to_string(), load, bytes)], cache)
    }

    #[test]
    fn a_function_runs_from_the_previous_record_past_padding_to_its_own_record() {
        let d = directory(None);
        let tab = FunctionTable::build(&d, &d.objects()[0]).unwrap();
        let rows: Vec<(u64, u64, &str)> = tab.rows.iter().map(|r| (r.start, r.end, r.name.as_str())).collect();
        assert_eq!(
            rows,
            [(0x1000, 0x1008, "firstFn__Fv"), (0x1018, 0x1024, "secondFn__Fi"), (0x1030, 0x1034, "thirdOne")]
        );
        assert_eq!(tab.lookup(0x1004).unwrap().name, "firstFn__Fv");
        assert_eq!(tab.lookup(0x1018).unwrap().name, "secondFn__Fi");
        assert!(tab.lookup(0x1008).is_none() && tab.lookup(0x1014).is_none() && tab.lookup(0xfff).is_none());
        assert!(tab.lookup(0x1034).is_none());
    }

    #[test]
    fn an_object_with_no_records_has_no_functions_and_markers_do_not_overlap() {
        let d = CopyDirectory::new(vec![("x".to_string(), 0, vec![0x60; 64])], None);
        assert!(FunctionTable::build(&d, &d.objects()[0]).unwrap().is_empty());
        // e3c2e3c2e3c2: one marker, and a record cut short at the object's end is not read
        let mut bytes = vec![0xe3, 0xc2, 0xe3, 0xc2, 0xe3, 0xc2];
        bytes.extend_from_slice(&[0; 3]);
        let d = CopyDirectory::new(vec![("x".to_string(), 0, bytes)], None);
        assert!(FunctionTable::build(&d, &d.objects()[0]).unwrap().is_empty());
    }

    #[test]
    fn a_table_is_kept_in_the_cache_under_the_objects_bytes_and_read_back() {
        let cache = temp_path("symcache");
        let d = directory(Some(&cache));
        let o = &d.objects()[0];
        let built = FunctionTable::load(&d, o).unwrap();
        let path = FunctionTable::cache_path(&d, o).unwrap().unwrap();
        let file = path.file_name().unwrap().to_str().unwrap().to_string();
        assert!(file.starts_with("80900701_00001000_") && file.ends_with("_symbols.tsv") && file.len() == 18 + 64 + 12);
        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(
            text,
            "# start\tend\tname  (from the traceback records in 80900701)\n# descriptors 1=2 none=1\n\
             00001000\t00001008\tfirstFn__Fv\n00001018\t00001024\tsecondFn__Fi\n00001030\t00001034\tthirdOne\n"
        );
        // the cache is what is read: a row changed there is the row returned, with the counts
        std::fs::write(&path, text.replace("thirdOne", "fromTheCache")).unwrap();
        let cached = FunctionTable::load(&d, o).unwrap();
        assert_eq!(cached.rows[2].name, "fromTheCache");
        assert_eq!(cached.rows[..2], built.rows[..2]);
        assert_eq!(cached.formats, built.formats);
        // a file without the counts was kept by a reader of fewer descriptors: built again
        std::fs::write(&path, text.replace("# descriptors 1=2 none=1\n", "").replace("thirdOne", "fromTheCache")).unwrap();
        assert_eq!(FunctionTable::load(&d, o).unwrap(), built);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
        let tables = copy_tables(&CopyDirectory::new(Vec::new(), None), vec![("80900701".to_string(), 0x1000, object().0)], None).unwrap();
        assert_eq!((tables[0].0.as_str(), tables[0].1.len(), tables[0].2), ("80900701", 3, 0x1000));
        std::fs::remove_dir_all(cache).unwrap();
    }

    /// [`descriptor`] of format `version`: the same layout.
    fn descriptor_of(version: u8, entry: u32, text: &str) -> Vec<u8> {
        let mut d = descriptor(entry, text);
        d[Descriptor::from_profile(profile::default()).unwrap().format] = version;
        d
    }

    /// An object loaded at 0x1000 whose descriptors are of format `version`: two functions,
    /// each record's pointer on its descriptor; the first descriptor names its function, the
    /// second an entry outside the second function's span.  Each descriptor is followed by one
    /// no record points at, which names the function after it.
    fn versioned(version: u8) -> (Vec<u8>, u64) {
        let load = 0x1000u32;
        let desc = 0x100u32;
        let mut code = Vec::new();
        code.extend_from_slice(&[BLR, BLR].concat()); // 0x00..0x08  first
        code.extend_from_slice(&record(load + desc)); // 0x08..0x14
        code.extend_from_slice(&[BLR, BLR].concat()); // 0x14..0x1c  second
        code.extend_from_slice(&record(load + desc + 0x100)); // 0x1c..0x28
        code.resize(desc as usize, 0);
        code.extend_from_slice(&descriptor_of(version, load, "ownName__Fv")); // +0x00
        code.extend_from_slice(&descriptor_of(1, load + 0x800, "neighbour__Fv")); // +0x48
        code.resize(desc as usize + 0x100, 0);
        code.extend_from_slice(&descriptor_of(version, load + 0x400, "elsewhere__Fv")); // +0x100
        code.extend_from_slice(&descriptor_of(1, load + 0x900, "theNextOne__Fv")); // +0x148
        code.resize(desc as usize + 0x400, 0);
        (code, load as u64)
    }

    fn versioned_table(version: u8) -> FunctionTable {
        let (bytes, load) = versioned(version);
        let d = CopyDirectory::new(vec![("80900701".to_string(), load, bytes)], None);
        FunctionTable::build(&d, &d.objects()[0]).unwrap()
    }

    #[test]
    fn a_descriptor_of_another_format_version_names_its_own_function() {
        for version in [1u8, 2, 0x7f] {
            let tab = versioned_table(version);
            let rows: Vec<(u64, u64, &str)> = tab.rows.iter().map(|r| (r.start, r.end, r.name.as_str())).collect();
            // the second record's descriptor names an entry outside its span: named by the last
            // identifier after the pointer, as before
            assert_eq!(rows, [(0x1000, 0x1008, "ownName__Fv"), (0x1014, 0x101c, "theNextOne__Fv")], "format {version}");
            assert_eq!(tab.formats, Formats { versions: BTreeMap::from([(version, 1)]), without: 1 });
        }
        assert_eq!(versioned_table(2).formats.line(), "format 2 x 1; 1 named without one");
    }

    #[test]
    fn a_descriptor_of_format_zero_is_no_descriptor() {
        // zeros where the version is: the first function is named by the last identifier after
        // its pointer -- the neighbour's
        let tab = versioned_table(0);
        assert_eq!(tab.rows[0].name, "neighbour__Fv");
        assert_eq!(tab.formats, Formats { versions: BTreeMap::new(), without: 2 });
        assert_eq!(tab.formats.line(), "none; 2 named without one");
    }

    #[test]
    fn the_matcher_reads_any_version_but_zero_and_only_an_entry_in_the_records_span() {
        let desc = Descriptor::from_profile(profile::default()).unwrap();
        let span = (0x1000, 0x1008);
        for version in [1u8, 2] {
            let (bytes, _) = versioned(version);
            assert!(desc.names(&bytes, 0x100, span), "format {version}");
            assert_eq!(FunctionTable::descriptor_name(&bytes, 0x100, Some(span), &desc), Some((version, "ownName__Fv".to_string())));
            // the entry outside the record's span
            assert!(!desc.names(&bytes, 0x100, (0x1014, 0x101c)), "format {version}");
            assert!(!desc.names(&bytes, 0x200, (0x1014, 0x101c)), "format {version}");
        }
        let (bytes, _) = versioned(0);
        assert!(!desc.names(&bytes, 0x100, span));
        assert_eq!(desc.format_at(&bytes, 0x100), None);
        // the header's other bytes are as declared
        let mut other = versioned(2).0;
        other[0x100 + 1] = 0x01;
        assert!(!desc.names(&other, 0x100, span));
        assert_eq!(desc.format_at(&other, 0x100), None);
    }

    #[test]
    fn a_format_byte_outside_the_header_is_refused() {
        let table = crate::profile::DEFAULT_TABLE.replace("descriptor_format = 0x00", "descriptor_format = 0x02");
        let p = Profile::from_text(&table, "t.toml").unwrap();
        let e = Descriptor::from_profile(&p).unwrap_err();
        assert!(e.message.contains("descriptor_format 0x2 is not a byte of descriptor_header [1, 0]"), "{e}");
    }

    #[test]
    fn the_counts_add_and_read_back_from_their_cache_line() {
        let mut f = Formats { versions: BTreeMap::from([(1, 5)]), without: 2 };
        f.add(&Formats { versions: BTreeMap::from([(1, 1), (2, 3)]), without: 1 });
        assert_eq!(f.line(), "format 1 x 6, format 2 x 3; 3 named without one");
        assert_eq!(f.cache_line(), "# descriptors 1=6 2=3 none=3");
        assert_eq!(Formats::parse(&f.cache_line()), Some(f));
        assert_eq!(Formats::parse("# start\tend\tname"), None);
        assert_eq!(Formats::parse("# descriptors x=1"), None);
    }

    fn form(lo: u64, hi: u64, base: u64, object: &str) -> Form {
        Form { lo, hi, base, object: object.to_string(), ea: HI | (lo + base) & M32 }
    }

    /// The object above placed twice: as the nucleus at real 0x20000 (its code mapped at
    /// ffffffff_80020000 and, its second half, at ffffffff_fedc8020) and as another object at
    /// real 0x40000 (mapped at its load address).  With main store as it reads: the object's
    /// bytes at 0x20000, nothing elsewhere.
    fn placed() -> (PlacedSymbols, Box<ReadReal<'static>>) {
        let (bytes, load) = object();
        let d = directory(None);
        let table = FunctionTable::build(&d, &d.objects()[0]).unwrap();
        let memory = bytes.clone();
        let read: Box<ReadReal<'static>> = Box::new(move |real, n| {
            let at = real.checked_sub(0x20000)? as usize;
            memory.get(at..at + n).map(<[u8]>::to_vec)
        });
        let tables = vec![
            PlacedTable { real_base: 0x40000, real_end: 0x40000 + bytes.len() as u64, table: table.clone(), load_addr: load, obj_id: "80900702".into() },
            PlacedTable { real_base: 0x20000, real_end: 0x20000 + bytes.len() as u64, table, load_addr: load, obj_id: "80900701".into() },
        ];
        let n = bytes.len() as u64;
        let forms = [
            form(0x20000, 0x20020, 0x8000_0000, "80900701"),
            form(0x20020, 0x20000 + n, 0xFEDC_8000, "80900701"),
            form(0x40000, 0x40000 + n, (load + 0x1_0000_0000 - 0x40000) & M32, "80900702"),
        ];
        (PlacedSymbols::new(tables, &forms), read)
    }

    #[test]
    fn names_and_ranges_are_real_addresses_of_what_was_placed() {
        let (s, _) = placed();
        assert!(s.placed());
        assert_eq!(s.name_real(0x20000).as_deref(), Some("firstFn__Fv"));
        assert_eq!(s.name_real(0x2001c).as_deref(), Some("secondFn__Fi+0x4"));
        assert_eq!(s.name_real(0x20008), None);
        assert_eq!(s.name_real(0x90000), None);
        assert_eq!(s.function_start(0x40020), Some(0x40018));
        // placement order, then address order; a prefix matches every name that starts with it
        assert_eq!(s.real_ranges(&["second"]), [(0x40018, 0x40024), (0x20018, 0x20024)]);
        assert_eq!(
            s.real_ranges(&["third", "first", "firstFn"]),
            [(0x40000, 0x40008), (0x40030, 0x40034), (0x20000, 0x20008), (0x20030, 0x20034)]
        );
        assert!(s.real_ranges(&["zzz"]).is_empty());
        assert_eq!(
            s.ranges_with_objects("thirdOne"),
            [(0x40030, 0x40034, Some("80900702".to_string())), (0x20030, 0x20034, Some("80900701".to_string()))]
        );
    }

    #[test]
    fn an_instruction_executes_under_every_base_its_object_is_mapped_at() {
        let (s, _) = placed();
        // the nucleus: the run that holds it, then its object's other run, then real itself;
        // each as the sign-extended, the 32-bit and the high-bit form
        let forms = s.real_forms(0x20018);
        assert_eq!(forms.len(), 9);
        assert_eq!(forms[..3], [0xFFFF_FFFF_8002_0018, 0x8002_0018, 0x8000_0000_8002_0018]);
        assert_eq!(forms[3], 0xFFFF_FFFF_0000_0000 | (0x20018 + 0xFEDC_8000u64) & 0xFFFF_FFFF);
        assert_eq!(forms[6..], [0xFFFF_FFFF_0002_0018, 0x2_0018, 0x8000_0000_0002_0018]);
        assert_eq!(s.bases(0x20024), [0xFEDC_8000, 0x8000_0000, 0]);
        // the other object: under its load address, then real
        assert_eq!(s.real_forms(0x40018)[..3], [0xFFFF_FFFF_0000_1018, 0x1018, 0x8000_0000_0000_1018]);
        assert_eq!(s.real_forms(0x40018).len(), 6);
        assert!(s.real_forms(0x90000).is_empty());

        // code is named through its effective address's own forms; an address outside every
        // object's forms is shown by its segment, whatever frame it is fetched from
        assert_eq!(s.name_code(0xFFFF_FFFF_8002_001C), "secondFn__Fi+0x4");
        assert_eq!(s.name_code(0xFFFF_FFFF_0000_1018), "secondFn__Fi");
        assert_eq!(s.name_code(0x2ABC_03EC_2B00_4814), "segment 0x2abc03ec2b +0x4814");
        assert_eq!(s.name_real(0x2001C).as_deref(), Some("secondFn__Fi+0x4"), "the frame's name, as placed");
        assert_eq!(segment_form(0xFFFF_FFFF_F21C_6814), "segment 0xfffffffff2 +0x1c6814");
        assert_eq!(s.function_start_ea(0xFFFF_FFFF_8002_0020), Some(0xFFFF_FFFF_8002_0018));
        assert_eq!(s.function_start_ea(0x2ABC_03EC_2B00_4814), None);

        // a name resolves to the first object placed that has it
        assert_eq!(s.resolve("secondFn__Fi"), Some(0xFFFF_FFFF_0000_1018));
        assert_eq!(s.resolve("nothing"), None);
        assert_eq!(s.forms("secondFn__Fi + 0x8").unwrap().0, 0x40020);
        assert_eq!(s.forms("secondFn__Fi+4").unwrap().0, 0x4001c);
        assert!(s.forms("secondFn__Fi+x").is_none());

        // an effective address names its instruction through any of its forms
        assert_eq!(s.name(0xFFFF_FFFF_8002_0018).as_deref(), Some("secondFn__Fi"));
        assert_eq!(s.name(0x8000_0000_8002_001c).as_deref(), Some("secondFn__Fi+0x4"));
        assert_eq!(s.name(0x1234_0000_8002_0018), None);
    }

    #[test]
    fn the_resolver_finds_a_role_through_the_placed_symbols_in_any_placed_object() {
        let (s, read) = placed();
        let s = s.in_store(&read);
        let table = "[roles.r]\nkind = \"site\"\nsymbol = \"second\"\nrule = \"trap_return\"\n";
        let p = crate::profile::Profile::from_text(table, "t.toml").unwrap();
        let mut r = profile::Resolver::new(&p, &s);
        assert_eq!(r.function("r").unwrap().len(), 2, "the name in both placed objects");
        let e = r.found("r").unwrap_err().0;
        assert!(e.contains("2 functions named second") && e.contains("in 80900702") && e.contains("in 80900701"), "{e}");
    }

    /// The objects of a copy whose map is (real lo, real hi, base): the nucleus in two runs,
    /// the vector at its real address, an object no row was ever written for.
    fn mapped() -> PlacedSymbols {
        let placed = [("80900702", 0x0u64, 0x20000u64), ("80900701", 0x20000, 0x10000), ("80900801", 0x30000, 0x8000), ("80900799", 0x40000, 0x10000)];
        let tables = placed
            .iter()
            .map(|(oid, base, size)| PlacedTable { real_base: *base, real_end: base + size, table: FunctionTable::default(), load_addr: *base, obj_id: oid.to_string() })
            .collect();
        let forms = [
            Form { lo: 0x0, hi: 0x10000, base: 0x0, object: "80900702".into(), ea: HV },
            Form { lo: 0x20000, hi: 0x28000, base: 0xFEFE_0000, object: "80900701".into(), ea: HI | 0xFF00_0000 },
            Form { lo: 0x28000, hi: 0x30000, base: 0x8000_0000, object: "80900701".into(), ea: HI | 0x8002_8000 },
            Form { lo: 0x40000, hi: 0x50000, base: 0x80FC_1000, object: "80900799".into(), ea: HI | 0x8100_1000 },
            Form { lo: 0x30000, hi: 0x38000, base: 0xF1FD_1000, object: "80900801".into(), ea: HI | 0xF200_1000 },
        ];
        PlacedSymbols::new(tables, &forms)
    }

    #[test]
    fn an_instruction_executes_under_its_runs_base_first_and_its_bare_real_last() {
        let forms = mapped().real_forms(0x28010);
        assert_eq!(forms[..3], [HI | 0x8002_8010, 0x8002_8010, HV | 0x8002_8010]);
        // the object's other run's base, then the bare real address
        assert!(forms.contains(&(HI | 0xFF00_8010)));
        assert_eq!(forms[forms.len() - 3..], [HI | 0x28010, 0x28010, HV | 0x28010]);
    }

    #[test]
    fn an_object_no_row_was_written_for_gets_its_forms_from_the_map() {
        let s = mapped();
        assert_eq!(s.real_forms(0x40020)[0], HI | 0x8100_1020);
        assert_eq!(s.real_of_ea(HI | 0x8100_1020), Some(0x40020));
    }

    #[test]
    fn an_effective_address_resolves_through_the_run_that_maps_it() {
        let s = mapped();
        assert_eq!(s.real_of_ea(HI | 0xFF00_0010), Some(0x20010));
        assert_eq!(s.real_of_ea(HI | 0xF200_1010), Some(0x30010));
        assert_eq!(s.real_of_ea(0x30010), Some(0x30010), "the bare real");
        assert_eq!(s.real_of_ea(HI | 0x1234_5678), None);
        assert_eq!(s.real_of_ea(0x1234_0000_0000_0000), None);
    }

    #[test]
    fn without_a_map_only_the_bare_real_forms_remain() {
        let tables = vec![PlacedTable { real_base: 0, real_end: 0x20000, table: FunctionTable::default(), load_addr: 0, obj_id: "80900702".into() }];
        let s = PlacedSymbols::new(tables, &[]);
        assert_eq!(s.real_forms(0x100), [HI | 0x100, 0x100, HV | 0x100]);
        assert!(s.real_forms(0x20000).is_empty() && s.bases(0x20000).is_empty());
    }
}
