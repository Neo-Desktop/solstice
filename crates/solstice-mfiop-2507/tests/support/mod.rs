//! Disk images for the tests: a raw file of 520-byte sectors or a qcow2 image, both opened
//! read-only.  Sectors the card writes are kept in memory; the image is never written.

use solstice_mfiop_2507::disk::{BlockStore, StoreError, SECTOR};
use std::collections::{BTreeMap, HashMap};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};

fn err(e: std::io::Error) -> StoreError {
    StoreError(e.to_string())
}

/// A qcow2 image (version 2 or 3, no backing file, no compression), read-only.
struct Qcow2 {
    f: File,
    cluster: u64,
    l2_entries: u64,
    l1: Vec<u64>,
    l2: HashMap<u64, Vec<u64>>,
    size: u64,
}

impl Qcow2 {
    fn open(mut f: File) -> Result<Qcow2, String> {
        let mut h = [0u8; 72];
        f.read_exact(&mut h).map_err(|e| e.to_string())?;
        if &h[..4] != b"QFI\xfb" {
            return Err("not a qcow2 image".into());
        }
        let be64 = |o: usize| u64::from_be_bytes(h[o..o + 8].try_into().unwrap());
        let be32 = |o: usize| u32::from_be_bytes(h[o..o + 4].try_into().unwrap());
        if be64(8) != 0 {
            return Err("a qcow2 image with a backing file".into());
        }
        let cluster = 1u64 << be32(20);
        let (l1n, l1o) = (be32(36) as usize, be64(40));
        f.seek(SeekFrom::Start(l1o)).map_err(|e| e.to_string())?;
        let mut b = vec![0u8; 8 * l1n];
        f.read_exact(&mut b).map_err(|e| e.to_string())?;
        let l1 = b.chunks(8).map(|c| u64::from_be_bytes(c.try_into().unwrap())).collect();
        Ok(Qcow2 { f, cluster, l2_entries: cluster / 8, l1, l2: HashMap::new(), size: be64(24) })
    }

    fn host_cluster(&mut self, vc: u64) -> Result<Option<u64>, StoreError> {
        let (i1, i2) = (vc / self.l2_entries, vc % self.l2_entries);
        let l2o = self.l1.get(i1 as usize).copied().unwrap_or(0) & 0x00FF_FFFF_FFFF_FE00;
        if l2o == 0 {
            return Ok(None);
        }
        if !self.l2.contains_key(&l2o) {
            let mut b = vec![0u8; self.cluster as usize];
            self.f.seek(SeekFrom::Start(l2o)).map_err(err)?;
            self.f.read_exact(&mut b).map_err(err)?;
            self.l2.insert(l2o, b.chunks(8).map(|c| u64::from_be_bytes(c.try_into().unwrap())).collect());
        }
        let e = self.l2[&l2o][i2 as usize];
        if e & (1 << 62) != 0 {
            return Err(StoreError("a compressed qcow2 cluster".into()));
        }
        let o = e & 0x00FF_FFFF_FFFF_FE00;
        Ok((o != 0).then_some(o))
    }

    fn read(&mut self, mut off: u64, out: &mut [u8]) -> Result<(), StoreError> {
        let mut done = 0;
        while done < out.len() {
            let (vc, co) = (off / self.cluster, off % self.cluster);
            let k = ((self.cluster - co) as usize).min(out.len() - done);
            match self.host_cluster(vc)? {
                None => out[done..done + k].fill(0),
                Some(o) => {
                    self.f.seek(SeekFrom::Start(o + co)).map_err(err)?;
                    self.f.read_exact(&mut out[done..done + k]).map_err(err)?;
                }
            }
            off += k as u64;
            done += k;
        }
        Ok(())
    }
}

enum Image {
    Raw(File),
    Qcow2(Qcow2),
}

/// A disk image of 520-byte sectors, read-only, with the card's writes kept beside it.
pub struct ImageStore {
    image: Image,
    sectors: u64,
    written: BTreeMap<u64, Box<[u8; SECTOR]>>,
}

impl ImageStore {
    pub fn open(path: &str) -> Result<ImageStore, String> {
        let mut f = File::open(path).map_err(|e| format!("{path}: {e}"))?;
        let mut magic = [0u8; 4];
        let is_qcow2 = f.read_exact(&mut magic).is_ok() && &magic == b"QFI\xfb";
        f.seek(SeekFrom::Start(0)).map_err(|e| e.to_string())?;
        let (image, bytes) = if is_qcow2 {
            let q = Qcow2::open(f)?;
            let size = q.size;
            (Image::Qcow2(q), size)
        } else {
            let size = f.metadata().map_err(|e| e.to_string())?.len();
            (Image::Raw(f), size)
        };
        Ok(ImageStore { image, sectors: bytes / SECTOR as u64, written: BTreeMap::new() })
    }
}

impl BlockStore for ImageStore {
    fn sectors(&self) -> u64 {
        self.sectors
    }
    fn read(&mut self, lba: u64, into: &mut [u8; SECTOR]) -> Result<(), StoreError> {
        if let Some(s) = self.written.get(&lba) {
            *into = **s;
            return Ok(());
        }
        let off = lba * SECTOR as u64;
        match &mut self.image {
            Image::Raw(f) => {
                f.seek(SeekFrom::Start(off)).map_err(err)?;
                f.read_exact(into).map_err(err)
            }
            Image::Qcow2(q) => q.read(off, into),
        }
    }
    fn write(&mut self, lba: u64, from: &[u8; SECTOR]) -> Result<(), StoreError> {
        self.written.insert(lba, Box::new(*from));
        Ok(())
    }
}
