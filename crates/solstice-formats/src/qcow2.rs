//! The QEMU copy-on-write disk format, version 3 (`qcow2`, "compat=1.1"): its header, the
//! entries of its two-level cluster map, and its snapshot table, read and written here so that a
//! DASD image can be one without a crate outside this workspace.  What reads and writes the
//! file through these is `solstice_devices::qcow2`.
//!
//! A qcow2 file is a run of clusters (a power of two from 512 bytes to 2 MiB; the machine makes
//! 64 KiB ones).  Cluster 0 holds the header.  The guest's bytes are mapped through the **L1
//! table** (one entry per L2 table) and the **L2 tables** (one entry per guest cluster); an
//! entry says the guest cluster is unallocated (it reads from the backing file, or as zeros),
//! reads as zeros, is stored at a host offset, or is stored **compressed**.  Every cluster of
//! the file has a reference count, kept in refcount blocks the refcount table points to; a
//! cluster counted more than once is shared with a snapshot and is copied before it is written.
//! An internal **snapshot** is a saved copy of the L1 table with its id, name and times.
//!
//! The machine reads and writes uncompressed images.  A compressed cluster is described here as
//! [`Cluster::Compressed`] (its host offset and its stored length), and its compression type is
//! read from the header ([`Compression`]): the one place that would inflate it is the engine's,
//! and today it refuses the image, naming the compression.  What else this engine refuses is
//! said by [`Header::unsupported`].

/// The first four bytes of every qcow2 file.
pub const MAGIC: [u8; 4] = *b"QFI\xfb";
/// The version the machine writes, and the only one it reads.
pub const VERSION: u32 = 3;
/// The header's length as the machine writes it: version 3's fields through the compression
/// type and its padding.
pub const HEADER_LENGTH: u32 = 112;
/// The cluster size the machine makes (64 KiB): one L2 table maps 512 MiB of the unit, and a
/// cluster left unwritten costs the host nothing.
pub const CLUSTER_BITS: u32 = 16;
/// The cluster sizes the format allows (512 bytes to 2 MiB).
pub const CLUSTER_BITS_RANGE: std::ops::RangeInclusive<u32> = 9..=21;
/// Refcounts of 16 bits (`refcount_order` 4), the only width the engine keeps.
pub const REFCOUNT_ORDER: u32 = 4;
/// The largest the format allows: 64-bit counts.
pub const MAX_REFCOUNT_ORDER: u32 = 6;
/// The largest L1 table the format's readers accept (QEMU's limit).
pub const MAX_L1_BYTES: u64 = 32 << 20;
/// The largest refcount table the format's readers accept (QEMU's limit).
pub const MAX_REFCOUNT_TABLE_BYTES: u64 = 8 << 20;
/// The longest backing file name the format's readers accept (QEMU's limit).
pub const MAX_BACKING_NAME: u32 = 1023;
/// The largest snapshot table the engine reads or writes (QEMU's limit).
pub const MAX_SNAPSHOT_TABLE_BYTES: u64 = 64 << 20;
/// The most snapshots, and the most extra data one snapshot entry may carry (QEMU's limits).
pub const MAX_SNAPSHOTS: u32 = 65536;
pub const MAX_SNAPSHOT_EXTRA_DATA: usize = 1024;

/// Incompatible feature bits (header +72): an image with a bit the reader does not know is not
/// opened.
pub mod incompatible {
    /// The refcounts may be stale: a writer (lazy refcounts, or this engine part way through a
    /// change) stopped before they were whole again.
    pub const DIRTY: u64 = 1 << 0;
    /// The image is marked corrupt.
    pub const CORRUPT: u64 = 1 << 1;
    /// The guest's bytes are in an external data file.
    pub const EXTERNAL_DATA: u64 = 1 << 2;
    /// The header names a compression type at +104 (other than deflate).
    pub const COMPRESSION_TYPE: u64 = 1 << 3;
    /// L2 entries are 16 bytes with subcluster bitmaps.
    pub const EXTENDED_L2: u64 = 1 << 4;
    pub const KNOWN: u64 = DIRTY | CORRUPT | EXTERNAL_DATA | COMPRESSION_TYPE | EXTENDED_L2;
}

/// Autoclear feature bits (header +88): a writer that does not keep what a bit says clears it.
pub mod autoclear {
    /// The header extension of persistent dirty bitmaps is valid.
    pub const BITMAPS: u64 = 1 << 0;
}

/// The header extension that names the bitmap directory.
pub const EXTENSION_BITMAPS: u32 = 0x2385_2875;

/// The bitmap directory a bitmaps header extension names: how many bitmaps, and the
/// directory's length and host offset.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BitmapsExtension {
    pub nb_bitmaps: u32,
    pub directory_size: u64,
    pub directory_offset: u64,
}

/// The bitmaps extension among the header extensions that follow the header in cluster 0
/// (`b`, the cluster), if there is one.
pub fn bitmaps_extension(b: &[u8], header_length: u32) -> Option<BitmapsExtension> {
    let mut p = header_length as usize;
    while p.checked_add(8).is_some_and(|e| e <= b.len()) {
        let (kind, len) = (be32(b, p), be32(b, p + 4) as usize);
        if kind == 0 {
            return None;
        }
        let data = p + 8;
        if kind == EXTENSION_BITMAPS && len >= 24 && data.checked_add(24).is_some_and(|e| e <= b.len()) {
            return Some(BitmapsExtension { nb_bitmaps: be32(b, data), directory_size: be64(b, data + 8), directory_offset: be64(b, data + 16) });
        }
        p = data.checked_add((len + 7) & !7)?;
    }
    None
}

/// The bitmap tables a bitmap directory (`b`, `count` entries) names: each one's host offset and
/// its entries.
pub fn bitmap_tables(b: &[u8], count: u32) -> Result<Vec<(u64, u32)>, Qcow2Error> {
    let cut = || Qcow2Error("the bitmap directory is cut short".into());
    let mut out = Vec::new();
    let mut p = 0usize;
    for _ in 0..count {
        if p.checked_add(24).map_or(true, |e| e > b.len()) {
            return Err(cut());
        }
        out.push((be64(b, p), be32(b, p + 8)));
        // +12 flags, +16 type, +17 granularity, +18 the name's length, +20 the extra data's
        let name = u16::from_be_bytes([b[p + 18], b[p + 19]]) as usize;
        let extra = be32(b, p + 20) as usize;
        let end = (p + 24).checked_add(extra).and_then(|e| e.checked_add(name)).ok_or_else(cut)?;
        if end > b.len() {
            return Err(cut());
        }
        p = (end + 7) & !7;
    }
    Ok(out)
}

/// Bits of an L1 entry and a standard L2 entry.
pub const OFLAG_COPIED: u64 = 1 << 63;
pub const OFLAG_COMPRESSED: u64 = 1 << 62;
pub const OFLAG_ZERO: u64 = 1;
/// The host offset of an L1 entry's L2 table or a standard L2 entry's cluster.
pub const OFFSET_MASK: u64 = 0x00ff_ffff_ffff_fe00;

/// How compressed clusters are compressed (header +104 when [`incompatible::COMPRESSION_TYPE`]
/// is set, deflate otherwise).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Compression {
    Deflate,
    Zstd,
    Other(u8),
}

impl Compression {
    pub fn of(byte: u8) -> Compression {
        match byte {
            0 => Compression::Deflate,
            1 => Compression::Zstd,
            b => Compression::Other(b),
        }
    }

    pub fn name(self) -> String {
        match self {
            Compression::Deflate => "deflate".into(),
            Compression::Zstd => "zstd".into(),
            Compression::Other(b) => format!("compression type {b}"),
        }
    }
}

/// A file that is not a qcow2 image the machine can use, and why.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Qcow2Error(pub String);

impl std::fmt::Display for Qcow2Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Qcow2Error {}

fn be32(b: &[u8], at: usize) -> u32 {
    u32::from_be_bytes(b[at..at + 4].try_into().expect("4 bytes"))
}

fn be64(b: &[u8], at: usize) -> u64 {
    u64::from_be_bytes(b[at..at + 8].try_into().expect("8 bytes"))
}

/// Whether `bytes` (a file's first bytes) begin a qcow2 file.
pub fn is_qcow2(bytes: &[u8]) -> bool {
    bytes.len() >= 4 && bytes[..4] == MAGIC
}

/// The header's fields, at their offsets in cluster 0.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Header {
    pub version: u32,
    /// +8, +16: the backing file's name, in cluster 0 (0 and 0: none).
    pub backing_file_offset: u64,
    pub backing_file_size: u32,
    pub cluster_bits: u32,
    /// +24: the guest's size in bytes.
    pub size: u64,
    pub crypt_method: u32,
    pub l1_size: u32,
    pub l1_table_offset: u64,
    pub refcount_table_offset: u64,
    pub refcount_table_clusters: u32,
    pub nb_snapshots: u32,
    pub snapshots_offset: u64,
    pub incompatible_features: u64,
    pub compatible_features: u64,
    pub autoclear_features: u64,
    pub refcount_order: u32,
    pub header_length: u32,
    pub compression: Compression,
}

/// Header field offsets the engine rewrites in place.
pub mod at {
    pub const SIZE: u64 = 24;
    pub const L1_SIZE: u64 = 36;
    pub const L1_TABLE_OFFSET: u64 = 40;
    /// The refcount table's offset and, just after it, its length in clusters: one write.
    pub const REFCOUNT_TABLE_OFFSET: u64 = 48;
    pub const NB_SNAPSHOTS: u64 = 60;
    pub const SNAPSHOTS_OFFSET: u64 = 64;
    /// The incompatible feature bits, where the dirty bit is set and cleared.
    pub const INCOMPATIBLE_FEATURES: u64 = 72;
    pub const AUTOCLEAR_FEATURES: u64 = 88;
}

impl Header {
    /// The header of a new, empty image: `size` guest bytes in clusters of `1 << cluster_bits`,
    /// its refcount table at cluster 1 (one cluster), its first refcount block at cluster 2 and
    /// its L1 table from cluster 3.  A backing file's name of `backing_len` bytes follows the
    /// header in cluster 0.
    pub fn new(size: u64, cluster_bits: u32, backing_len: u32) -> Header {
        let cs = 1u64 << cluster_bits;
        Header {
            version: VERSION,
            backing_file_offset: if backing_len > 0 { u64::from(HEADER_LENGTH) + 8 } else { 0 },
            backing_file_size: backing_len,
            cluster_bits,
            size,
            crypt_method: 0,
            l1_size: l1_entries(size, cluster_bits) as u32,
            l1_table_offset: 3 * cs,
            refcount_table_offset: cs,
            refcount_table_clusters: 1,
            nb_snapshots: 0,
            snapshots_offset: 0,
            incompatible_features: 0,
            compatible_features: 0,
            autoclear_features: 0,
            refcount_order: REFCOUNT_ORDER,
            header_length: HEADER_LENGTH,
            compression: Compression::Deflate,
        }
    }

    /// The header at the start of `b` (at least 112 bytes, or the whole cluster 0).
    pub fn parse(b: &[u8]) -> Result<Header, Qcow2Error> {
        if !is_qcow2(b) {
            return Err(Qcow2Error("not a qcow2 file (no QFI\\xfb magic)".into()));
        }
        if b.len() < 72 {
            return Err(Qcow2Error(format!("the header is cut short ({} bytes)", b.len())));
        }
        let version = be32(b, 4);
        if version != VERSION {
            return Err(Qcow2Error(format!(
                "qcow2 version {version}: the machine reads version 3 only (`qemu-img amend -o compat=1.1` upgrades it)"
            )));
        }
        if b.len() < 104 {
            return Err(Qcow2Error(format!("the version 3 header is cut short ({} bytes)", b.len())));
        }
        let header_length = be32(b, 100);
        let incompatible_features = be64(b, 72);
        let compression = if header_length > 104 && b.len() > 104 && incompatible_features & incompatible::COMPRESSION_TYPE != 0 {
            Compression::of(b[104])
        } else {
            Compression::Deflate
        };
        Ok(Header {
            version,
            backing_file_offset: be64(b, 8),
            backing_file_size: be32(b, 16),
            cluster_bits: be32(b, 20),
            size: be64(b, 24),
            crypt_method: be32(b, 32),
            l1_size: be32(b, 36),
            l1_table_offset: be64(b, 40),
            refcount_table_offset: be64(b, 48),
            refcount_table_clusters: be32(b, 56),
            nb_snapshots: be32(b, 60),
            snapshots_offset: be64(b, 64),
            incompatible_features,
            compatible_features: be64(b, 80),
            autoclear_features: be64(b, 88),
            refcount_order: be32(b, 96),
            header_length,
            compression,
        })
    }

    /// The header's bytes ([`HEADER_LENGTH`] of them), as [`Header::parse`] reads them.
    pub fn encode(&self) -> Vec<u8> {
        let mut b = vec![0u8; HEADER_LENGTH as usize];
        b[0..4].copy_from_slice(&MAGIC);
        b[4..8].copy_from_slice(&self.version.to_be_bytes());
        b[8..16].copy_from_slice(&self.backing_file_offset.to_be_bytes());
        b[16..20].copy_from_slice(&self.backing_file_size.to_be_bytes());
        b[20..24].copy_from_slice(&self.cluster_bits.to_be_bytes());
        b[24..32].copy_from_slice(&self.size.to_be_bytes());
        b[32..36].copy_from_slice(&self.crypt_method.to_be_bytes());
        b[36..40].copy_from_slice(&self.l1_size.to_be_bytes());
        b[40..48].copy_from_slice(&self.l1_table_offset.to_be_bytes());
        b[48..56].copy_from_slice(&self.refcount_table_offset.to_be_bytes());
        b[56..60].copy_from_slice(&self.refcount_table_clusters.to_be_bytes());
        b[60..64].copy_from_slice(&self.nb_snapshots.to_be_bytes());
        b[64..72].copy_from_slice(&self.snapshots_offset.to_be_bytes());
        b[72..80].copy_from_slice(&self.incompatible_features.to_be_bytes());
        b[80..88].copy_from_slice(&self.compatible_features.to_be_bytes());
        b[88..96].copy_from_slice(&self.autoclear_features.to_be_bytes());
        b[96..100].copy_from_slice(&self.refcount_order.to_be_bytes());
        b[100..104].copy_from_slice(&self.header_length.to_be_bytes());
        if let Compression::Other(t) = self.compression {
            b[104] = t;
        } else if self.compression == Compression::Zstd {
            b[104] = 1;
        }
        b
    }

    pub fn cluster_size(&self) -> u64 {
        1 << self.cluster_bits
    }

    /// Why the engine cannot use an image with this header, or `None` when it can.  A
    /// compressed image is not refused here: its header does not say it holds compressed
    /// clusters, only how they would be compressed; the engine finds them in its tables.  Nor is
    /// one marked dirty: the engine reads it, and refuses to write it until it is repaired.
    pub fn unsupported(&self) -> Option<String> {
        if !CLUSTER_BITS_RANGE.contains(&self.cluster_bits) {
            return Some(format!("a cluster of 2^{} bytes (the format allows 2^9 to 2^21)", self.cluster_bits));
        }
        if self.crypt_method != 0 {
            return Some(format!("encryption (method {}) is not supported", self.crypt_method));
        }
        let unknown = self.incompatible_features & !incompatible::KNOWN;
        if unknown != 0 {
            return Some(format!("incompatible feature bits {unknown:#x} this engine does not know"));
        }
        let f = self.incompatible_features;
        if f & incompatible::CORRUPT != 0 {
            return Some("it is marked corrupt: `qemu-img check -r all` repairs it".into());
        }
        if f & incompatible::EXTERNAL_DATA != 0 {
            return Some("an external data file is not supported".into());
        }
        if f & incompatible::EXTENDED_L2 != 0 {
            return Some("extended L2 entries (subclusters) are not supported".into());
        }
        if self.refcount_order != REFCOUNT_ORDER {
            return Some(match 1u64.checked_shl(self.refcount_order) {
                Some(bits) if self.refcount_order <= MAX_REFCOUNT_ORDER => format!("{bits}-bit refcounts (this engine keeps 16-bit ones)"),
                _ => format!("refcounts of 2^{} bits (the format allows 2^{MAX_REFCOUNT_ORDER})", self.refcount_order),
            });
        }
        if u64::from(self.l1_size) * 8 > MAX_L1_BYTES || (self.l1_size as u64) < l1_entries(self.size, self.cluster_bits) {
            return Some(format!("an L1 table of {} entries for {} bytes", self.l1_size, self.size));
        }
        let cs = self.cluster_size();
        if self.header_length < 104 || u64::from(self.header_length) > cs {
            return Some(format!("a header of {} bytes", self.header_length));
        }
        if self.backing_file_size > MAX_BACKING_NAME || self.backing_file_offset.saturating_add(u64::from(self.backing_file_size)) > cs {
            return Some(format!(
                "a backing file name of {} bytes at {:#x} (the format allows {MAX_BACKING_NAME}, in the header's cluster)",
                self.backing_file_size, self.backing_file_offset
            ));
        }
        let rt_bytes = u64::from(self.refcount_table_clusters) * cs;
        if self.refcount_table_clusters == 0 || rt_bytes > MAX_REFCOUNT_TABLE_BYTES {
            return Some(format!("a refcount table of {} cluster(s) (the format allows {MAX_REFCOUNT_TABLE_BYTES} bytes)", self.refcount_table_clusters));
        }
        if self.nb_snapshots > MAX_SNAPSHOTS {
            return Some(format!("{} snapshots (the format allows {MAX_SNAPSHOTS})", self.nb_snapshots));
        }
        for (what, off, used) in [
            ("L1 table", self.l1_table_offset, self.l1_size > 0),
            ("refcount table", self.refcount_table_offset, true),
            ("snapshot table", self.snapshots_offset, self.nb_snapshots > 0),
        ] {
            if off % cs != 0 || (used && off == 0) {
                return Some(format!("its {what} at {off:#x}, not at the start of a cluster after the header"));
            }
        }
        None
    }

    /// Entries in one L2 table.
    pub fn l2_entries(&self) -> u64 {
        self.cluster_size() / 8
    }
}

/// `n / d` rounded up: the `d`-byte units that hold `n` bytes.  For any `n`: a header's sizes
/// come here before they are checked.  (`u64::div_ceil`, Rust 1.73, is past the 1.71 floor.)
pub fn div_ceil(n: u64, d: u64) -> u64 {
    n / d + u64::from(n % d != 0)
}

/// The L1 entries a guest of `size` bytes needs with clusters of `1 << cluster_bits`.
pub fn l1_entries(size: u64, cluster_bits: u32) -> u64 {
    let cs = 1u64 << cluster_bits;
    div_ceil(div_ceil(size, cs), cs / 8)
}

/// What one L2 entry says of its guest cluster.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cluster {
    /// Read from the backing file, or as zeros without one.
    Unallocated,
    /// Reads as zeros; `offset` is a host cluster kept for it (0: none).
    Zero { offset: u64 },
    /// Stored whole at host `offset`.
    Data { offset: u64 },
    /// Stored compressed at host `offset`, in `len` bytes (a whole number of 512-byte
    /// sectors, the last one possibly not all used).
    Compressed { offset: u64, len: u64 },
}

impl Cluster {
    /// The entry `e` of an L2 table with clusters of `1 << cluster_bits`.
    pub fn decode(e: u64, cluster_bits: u32) -> Cluster {
        if e & OFLAG_COMPRESSED != 0 {
            // the descriptor: host offset in bits 0..x-1, extra 512-byte sectors in x..61
            let x = 62 - (cluster_bits - 8);
            let offset = e & ((1u64 << x) - 1);
            let sectors = (e >> x) & ((1u64 << (62 - x)) - 1);
            let len = (sectors + 1) * 512 - (offset & 511);
            return Cluster::Compressed { offset, len };
        }
        let offset = e & OFFSET_MASK;
        if e & OFLAG_ZERO != 0 {
            Cluster::Zero { offset }
        } else if offset != 0 {
            Cluster::Data { offset }
        } else {
            Cluster::Unallocated
        }
    }

    /// The entry for this cluster; `copied` when its host cluster's refcount is exactly one.
    pub fn encode(self, copied: bool, cluster_bits: u32) -> u64 {
        let c = if copied { OFLAG_COPIED } else { 0 };
        match self {
            Cluster::Unallocated => 0,
            Cluster::Zero { offset } => offset | OFLAG_ZERO | if offset != 0 { c } else { 0 },
            Cluster::Data { offset } => offset | c,
            Cluster::Compressed { offset, len } => {
                let x = 62 - (cluster_bits - 8);
                let sectors = div_ceil((offset & 511) + len, 512) - 1;
                OFLAG_COMPRESSED | (sectors << x) | offset
            }
        }
    }

    /// The host cluster this entry holds a reference to, if any.  A compressed cluster refers to
    /// every host cluster its bytes touch: [`Cluster::host_clusters`].
    pub fn host(self) -> Option<u64> {
        match self {
            Cluster::Data { offset } | Cluster::Zero { offset } if offset != 0 => Some(offset),
            _ => None,
        }
    }

    /// The host clusters (their offsets) this entry holds a reference to.
    pub fn host_clusters(self, cluster_bits: u32) -> Vec<u64> {
        let cs = 1u64 << cluster_bits;
        match self {
            Cluster::Compressed { offset, len } => {
                let first = offset & !(cs - 1);
                let last = (offset + len - 1) & !(cs - 1);
                (0..=(last - first) / cs).map(|i| first + i * cs).collect()
            }
            _ => self.host().into_iter().collect(),
        }
    }
}

/// One entry of the snapshot table.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Snapshot {
    pub l1_table_offset: u64,
    pub l1_size: u32,
    /// The unique id (the machine numbers them "1", "2", ...).
    pub id: String,
    pub name: String,
    pub date_sec: u32,
    pub date_nsec: u32,
    pub vm_clock_nsec: u64,
    pub vm_state_size: u32,
    /// The guest's size when it was taken (the extra data's second field; the header's size
    /// when an older writer left none).
    pub disk_size: u64,
    /// Extra data past the two fields this engine reads, kept as it was.
    pub extra_rest: Vec<u8>,
}

/// The extra data the machine writes: the large VM state size and the disk size.
const EXTRA_DATA: usize = 16;

impl Snapshot {
    /// The bytes of one entry, padded to a multiple of 8.
    pub fn encode(&self) -> Vec<u8> {
        let mut b = Vec::with_capacity(64);
        b.extend_from_slice(&self.l1_table_offset.to_be_bytes());
        b.extend_from_slice(&self.l1_size.to_be_bytes());
        b.extend_from_slice(&(self.id.len() as u16).to_be_bytes());
        b.extend_from_slice(&(self.name.len() as u16).to_be_bytes());
        b.extend_from_slice(&self.date_sec.to_be_bytes());
        b.extend_from_slice(&self.date_nsec.to_be_bytes());
        b.extend_from_slice(&self.vm_clock_nsec.to_be_bytes());
        b.extend_from_slice(&self.vm_state_size.to_be_bytes());
        b.extend_from_slice(&((EXTRA_DATA + self.extra_rest.len()) as u32).to_be_bytes());
        b.extend_from_slice(&u64::from(self.vm_state_size).to_be_bytes());
        b.extend_from_slice(&self.disk_size.to_be_bytes());
        b.extend_from_slice(&self.extra_rest);
        b.extend_from_slice(self.id.as_bytes());
        b.extend_from_slice(self.name.as_bytes());
        while b.len() % 8 != 0 {
            b.push(0);
        }
        b
    }

    /// The `count` entries of a snapshot table in `b`, and the bytes they take there; `size` is
    /// the header's guest size, a snapshot's own when its extra data has none.
    pub fn parse_table(b: &[u8], count: u32, size: u64) -> Result<(Vec<Snapshot>, usize), Qcow2Error> {
        let cut = || Qcow2Error("the snapshot table is cut short".into());
        let mut out = Vec::new();
        let mut p = 0usize;
        for _ in 0..count {
            if p.checked_add(40).map_or(true, |e| e > b.len()) {
                return Err(cut());
            }
            let id_len = u16::from_be_bytes([b[p + 12], b[p + 13]]) as usize;
            let name_len = u16::from_be_bytes([b[p + 14], b[p + 15]]) as usize;
            let extra_len = be32(b, p + 36) as usize;
            if extra_len > MAX_SNAPSHOT_EXTRA_DATA {
                return Err(Qcow2Error(format!("a snapshot's extra data of {extra_len} bytes (the format allows {MAX_SNAPSHOT_EXTRA_DATA})")));
            }
            let l1_size = be32(b, p + 8);
            if u64::from(l1_size) * 8 > MAX_L1_BYTES {
                return Err(Qcow2Error(format!("a snapshot's L1 table of {l1_size} entries")));
            }
            let extra_at = p + 40;
            let id_at = extra_at.checked_add(extra_len).ok_or_else(cut)?;
            let end = id_at.checked_add(id_len + name_len).ok_or_else(cut)?;
            if end > b.len() {
                return Err(cut());
            }
            let extra = &b[extra_at..id_at];
            let disk_size = if extra.len() >= 16 { be64(extra, 8) } else { size };
            let text = |r: &[u8]| String::from_utf8(r.to_vec()).map_err(|_| Qcow2Error("a snapshot's id or name is not UTF-8".into()));
            out.push(Snapshot {
                l1_table_offset: be64(b, p),
                l1_size,
                id: text(&b[id_at..id_at + id_len])?,
                name: text(&b[id_at + id_len..end])?,
                date_sec: be32(b, p + 16),
                date_nsec: be32(b, p + 20),
                vm_clock_nsec: be64(b, p + 24),
                vm_state_size: be32(b, p + 32),
                disk_size,
                extra_rest: extra.get(EXTRA_DATA..).unwrap_or_default().to_vec(),
            });
            p = (end + 7) & !7;
        }
        Ok((out, p))
    }
}

/// A snapshot table's bytes.
pub fn encode_table(snapshots: &[Snapshot]) -> Vec<u8> {
    snapshots.iter().flat_map(Snapshot::encode).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_header_reads_back_and_is_supported() {
        let h = Header::new(0x7D_0000 * 520, CLUSTER_BITS, 0);
        assert_eq!(h.l1_size, 8, "a 6607's 3.97 GiB in 512 MiB L2 tables");
        let back = Header::parse(&h.encode()).unwrap();
        assert_eq!(back, h);
        assert_eq!(back.unsupported(), None);
    }

    #[test]
    fn what_the_engine_refuses_is_named() {
        let mut h = Header::new(1 << 20, CLUSTER_BITS, 0);
        let mut b = h.encode();
        b[7] = 2;
        assert!(Header::parse(&b).unwrap_err().0.contains("version 2"));
        assert!(Header::parse(b"RAW!").unwrap_err().0.contains("not a qcow2"));
        h.incompatible_features = incompatible::DIRTY;
        assert_eq!(h.unsupported(), None, "a dirty image is read, and repaired before it is written");
        for (bits, what) in [
            (incompatible::CORRUPT, "corrupt"),
            (incompatible::EXTERNAL_DATA, "external data"),
            (incompatible::EXTENDED_L2, "extended L2"),
            (1 << 9, "does not know"),
        ] {
            h.incompatible_features = bits;
            assert!(h.unsupported().unwrap().contains(what), "{what}");
        }
        h.incompatible_features = 0;
        h.crypt_method = 1;
        assert!(h.unsupported().unwrap().contains("encryption"));
        h.crypt_method = 0;
        h.refcount_order = 5;
        assert!(h.unsupported().unwrap().contains("32-bit refcounts"));
        for order in [7, 63, 64, 200, u32::MAX] {
            h.refcount_order = order;
            assert!(h.unsupported().unwrap().contains(&format!("refcounts of 2^{order} bits")), "{order}");
        }
    }

    /// A guest size at the top of the range needs more L1 entries than any table has: refused,
    /// with every cluster size, not wrapped round to a table of none.
    #[test]
    fn a_size_no_l1_table_covers_is_refused() {
        assert_eq!(div_ceil(u64::MAX, 1 << 16), 1 << 48);
        assert_eq!((div_ceil(0, 512), div_ceil(1, 512), div_ceil(512, 512), div_ceil(513, 512)), (0, 1, 1, 2));
        for bits in CLUSTER_BITS_RANGE {
            let mut h = Header::new(1 << 20, bits, 0);
            assert_eq!(h.unsupported(), None);
            for size in [u64::MAX, u64::MAX - 1, u64::MAX - (1 << bits) + 2, 1 << 63] {
                h.size = size;
                assert!(h.unsupported().unwrap().contains("an L1 table of"), "{size:#x} in clusters of 2^{bits}");
            }
        }
    }

    #[test]
    fn the_compression_type_is_read_from_the_header() {
        let mut h = Header::new(1 << 20, CLUSTER_BITS, 0);
        h.incompatible_features = incompatible::COMPRESSION_TYPE;
        h.compression = Compression::Zstd;
        let back = Header::parse(&h.encode()).unwrap();
        assert_eq!(back.compression, Compression::Zstd);
        assert_eq!(back.unsupported(), None, "the header alone does not refuse a compressed image");
    }

    #[test]
    fn l2_entries_decode_and_encode() {
        let b = CLUSTER_BITS;
        assert_eq!(Cluster::decode(0, b), Cluster::Unallocated);
        assert_eq!(Cluster::decode(OFLAG_ZERO, b), Cluster::Zero { offset: 0 });
        let d = Cluster::decode(0x5_0000 | OFLAG_COPIED, b);
        assert_eq!(d, Cluster::Data { offset: 0x5_0000 });
        assert_eq!(d.encode(true, b), 0x5_0000 | OFLAG_COPIED);
        assert_eq!(d.encode(false, b), 0x5_0000);
        // a compressed cluster: offset 0x12345 holding 3 sectors' worth from there
        let c = Cluster::Compressed { offset: 0x1_2345, len: 3 * 512 - 0x145 };
        let e = c.encode(false, b);
        assert_ne!(e & OFLAG_COMPRESSED, 0);
        assert_eq!(Cluster::decode(e, b), c);
        assert_eq!(c.host_clusters(b), vec![0x1_0000]);
    }

    #[test]
    fn a_snapshot_table_round_trips() {
        let s = |id: &str, name: &str| Snapshot {
            l1_table_offset: 0x4_0000,
            l1_size: 8,
            id: id.into(),
            name: name.into(),
            date_sec: 1,
            date_nsec: 2,
            vm_clock_nsec: 3,
            vm_state_size: 0,
            disk_size: 1 << 30,
            extra_rest: Vec::new(),
        };
        let table = vec![s("1", "first"), s("2", "a longer name of the second")];
        let bytes = encode_table(&table);
        assert_eq!(bytes.len() % 8, 0);
        assert_eq!(Snapshot::parse_table(&bytes, 2, 0).unwrap(), (table, bytes.len()));
        assert!(Snapshot::parse_table(&bytes[..bytes.len() - 9], 2, 0).is_err());
    }
}

#[cfg(test)]
mod bounds {
    use super::*;

    /// A header field past what the format's readers accept is refused by name, before anything
    /// is read or allocated by it.
    #[test]
    fn header_fields_past_the_formats_limits_are_refused() {
        let ok = Header::new(1 << 30, CLUSTER_BITS, 0);
        assert_eq!(ok.unsupported(), None);
        type Break = fn(&mut Header);
        let cases: [(Break, &str); 7] = [
            (|h| (h.backing_file_offset, h.backing_file_size) = (120, 1024), "backing file name of 1024"),
            (|h| (h.backing_file_offset, h.backing_file_size) = (65530, 10), "in the header's cluster"),
            (|h| h.refcount_table_clusters = 129, "refcount table of 129"),
            (|h| h.refcount_table_clusters = 0, "refcount table of 0"),
            (|h| h.nb_snapshots = 65537, "65537 snapshots"),
            (|h| h.l1_table_offset = 0x1_0200, "L1 table at 0x10200"),
            (|h| h.header_length = 0x2_0000, "a header of"),
        ];
        for (break_it, what) in cases {
            let mut h = ok.clone();
            break_it(&mut h);
            let why = h.unsupported().unwrap_or_default();
            assert!(why.contains(what), "{what}: {why}");
        }
    }

    /// A snapshot entry whose lengths run past the table, or past what the format allows, is
    /// refused rather than read; the table's length is the bytes on the file, whatever the
    /// engine would write in their place.
    #[test]
    fn a_snapshot_table_is_read_within_its_bounds_and_measured_as_found() {
        let s = Snapshot {
            l1_table_offset: 0x3_0000,
            l1_size: 8,
            id: "1".into(),
            name: "n".into(),
            date_sec: 0,
            date_nsec: 0,
            vm_clock_nsec: 0,
            vm_state_size: 0,
            disk_size: 1 << 30,
            extra_rest: Vec::new(),
        };
        let mut b = s.encode();
        // the entry rewritten with no extra data, as an older writer leaves it
        let mut old = b[..36].to_vec();
        old.extend_from_slice(&0u32.to_be_bytes());
        old.extend_from_slice(b"1n");
        old.resize(48, 0);
        let (t, len) = Snapshot::parse_table(&old, 1, 7).unwrap();
        assert_eq!((t[0].disk_size, len), (7, 48), "measured as found, not as it would be written ({})", encode_table(&t).len());
        // extra data longer than the format allows, then one that would wrap past the end
        b[36..40].copy_from_slice(&2000u32.to_be_bytes());
        assert!(Snapshot::parse_table(&b, 1, 0).unwrap_err().0.contains("extra data"));
        b[36..40].copy_from_slice(&1000u32.to_be_bytes());
        assert!(Snapshot::parse_table(&b, 1, 0).unwrap_err().0.contains("cut short"));
        b[36..40].copy_from_slice(&16u32.to_be_bytes());
        b[8..12].copy_from_slice(&u32::MAX.to_be_bytes());
        assert!(Snapshot::parse_table(&b, 1, 0).unwrap_err().0.contains("L1 table"));
    }

    /// The bitmaps extension is found past other header extensions, and a bitmap directory gives
    /// each table's offset and length, its entries padded to 8 bytes.
    #[test]
    fn the_bitmap_directory_is_found_and_read() {
        let mut c0 = Header::new(1 << 20, CLUSTER_BITS, 0).encode();
        c0.extend_from_slice(&0x6803_f857u32.to_be_bytes()); // a feature name table first
        c0.extend_from_slice(&5u32.to_be_bytes());
        c0.extend_from_slice(&[1, 2, 3, 4, 5, 0, 0, 0]);
        c0.extend_from_slice(&EXTENSION_BITMAPS.to_be_bytes());
        c0.extend_from_slice(&24u32.to_be_bytes());
        c0.extend_from_slice(&2u32.to_be_bytes());
        c0.extend_from_slice(&0u32.to_be_bytes());
        c0.extend_from_slice(&64u64.to_be_bytes());
        c0.extend_from_slice(&0x5_0000u64.to_be_bytes());
        c0.extend_from_slice(&[0; 8]);
        let ext = bitmaps_extension(&c0, HEADER_LENGTH).unwrap();
        assert_eq!(ext, BitmapsExtension { nb_bitmaps: 2, directory_size: 64, directory_offset: 0x5_0000 });
        assert_eq!(bitmaps_extension(&c0[..HEADER_LENGTH as usize + 8], HEADER_LENGTH), None);
        let entry = |table: u64, size: u32, name: &[u8], extra: usize| {
            let mut e = table.to_be_bytes().to_vec();
            e.extend_from_slice(&size.to_be_bytes());
            e.extend_from_slice(&[0, 0, 0, 1, 1, 16]);
            e.extend_from_slice(&(name.len() as u16).to_be_bytes());
            e.extend_from_slice(&(extra as u32).to_be_bytes());
            e.extend(std::iter::repeat(0).take(extra));
            e.extend_from_slice(name);
            e.resize((e.len() + 7) & !7, 0);
            e
        };
        let mut dir = entry(0x6_0000, 3, b"bm0", 0);
        dir.extend(entry(0x7_0000, 9, b"a-longer-name", 4));
        assert_eq!(bitmap_tables(&dir, 2).unwrap(), vec![(0x6_0000, 3), (0x7_0000, 9)]);
        assert!(bitmap_tables(&dir[..dir.len() - 8], 2).is_err());
    }
}
