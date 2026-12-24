//! The VLIC bundle's module map, and the module heads code carries: the names the trace, the
//! stop dump and the instruments print code addresses by (`#MODULE+6EC`).
//!
//! The map is derived from the bundle (IML load 80700800) placed at [`BASE`]: the bundle's own
//! module table at +0x800 (32-byte entries, name `#xxxxxxx` EBCDIC, 6-byte V=R address at +10),
//! plus any other name block `10 7B name` found at +4/+6/+8/+0xA/+0xE of a 16-byte aligned start
//! whose first byte is 5B/6F/97 (marked `*`); a module ends where the next one starts.  Table
//! entries whose code does not carry their own name block are data (`(data)`).  Code outside
//! the bundle is named by the module head at or below it ([`module_at`]).

use solstice_cpu_impi::address::VirtualAddress;
use solstice_cpu_impi::system::names::{self, ebcdic, trim, Symbols};
use solstice_cpu_impi::system::Cpu;

/// Where the bundle sits in real storage.
pub const BASE: u64 = 0x60000;

/// The bundle's module extents `(start, end, name)` in real addresses, sorted.
#[derive(Clone, Debug, Default)]
pub struct Modules {
    ext: Vec<(u64, u64, String)>,
}

impl Modules {
    /// The map's entries: (start, end, name) (a snapshot's).
    pub fn entries(&self) -> &[(u64, u64, String)] {
        &self.ext
    }

    /// A map from its entries.
    pub fn from_entries(ext: Vec<(u64, u64, String)>) -> Modules {
        Modules { ext }
    }

    /// The release year the bundle's modules were built in: the `yy` of the `yy.ddd` stamp that
    /// follows the name in every module head (`10 7B name 40 40 F9 Fy 4B Fd Fd Fd`), the year
    /// most heads carry.  V2R1's heads read 91, V2R2's 92, V2R3's 93, V3R2's 96.  `None` when no
    /// head carries a stamp.
    pub fn build_year(b: &[u8]) -> Option<u8> {
        let digit = |x: u8| (0xF0..=0xF9).contains(&x);
        let mut years = [0u32; 100];
        let mut i = 0;
        while i + 17 <= b.len() {
            if b[i] == 0x10 && b[i + 1] == 0x7B && b[i + 9] == 0x40 && b[i + 10] == 0x40 && digit(b[i + 11]) && digit(b[i + 12]) && b[i + 13] == 0x4B && digit(b[i + 14]) && digit(b[i + 15]) && digit(b[i + 16]) {
                let y = (b[i + 11] & 0x0F) * 10 + (b[i + 12] & 0x0F);
                years[y as usize] += 1;
                i += 17;
                continue;
            }
            i += 1;
        }
        let (y, n) = years.iter().enumerate().max_by_key(|&(_, n)| *n)?;
        (*n > 0).then_some(y as u8)
    }

    /// Derive the map from the bundle (IML load 80700800) placed at [`BASE`].
    pub fn from_bundle(b: &[u8]) -> Self {
        let mut starts: std::collections::BTreeMap<u64, String> = Default::default();
        let mut o = 0x800;
        while o + 0x20 <= 0x2000.min(b.len()) {
            let nm = &b[o..o + 8];
            if nm[0] != 0x7B {
                break;
            }
            let va = u64::from_be_bytes([
                0,
                0,
                b[o + 10],
                b[o + 11],
                b[o + 12],
                b[o + 13],
                b[o + 14],
                b[o + 15],
            ]);
            if va >> 32 != 0x8000 {
                break;
            }
            let real = va & 0xFFFF_FFFF;
            let fo = (real - BASE) as usize;
            let name = trim(&ebcdic(nm)).to_string();
            let body = &b[fo.min(b.len())..(fo + 0x30).min(b.len())];
            let mut needle = vec![0x10u8];
            let trimmed = {
                let mut n = nm.len();
                while n > 0 && nm[n - 1] == 0x40 {
                    n -= 1;
                }
                &nm[..n]
            };
            needle.extend_from_slice(trimmed);
            let present = body.windows(needle.len()).any(|w| w == needle.as_slice());
            starts.insert(
                real,
                if present {
                    name
                } else {
                    format!("{name}(data)")
                },
            );
            o += 0x20;
        }
        let mut p = 0x1100;
        while p + 1 < b.len() {
            let Some(k) = b[p..].windows(2).position(|w| w == [0x10, 0x7B]) else {
                break;
            };
            p += k;
            for k in [4usize, 6, 8, 0xA, 0xE] {
                if p < k {
                    continue;
                }
                let s = p - k;
                if s % 16 == 0 && !starts.contains_key(&(BASE + s as u64)) && s >= 0x1100 {
                    let h = b[s];
                    if matches!(h, 0x5B | 0x6F | 0x97) {
                        let nb = &b[p + 1..(p + 9).min(b.len())];
                        starts.insert(BASE + s as u64, format!("{}*", trim(&ebcdic(nb))));
                        break;
                    }
                }
            }
            p += 2;
        }
        let hi = BASE + b.len() as u64;
        let keys: Vec<u64> = starts.keys().copied().collect();
        let mut ext = Vec::with_capacity(keys.len());
        for (i, s) in keys.iter().enumerate() {
            let end = keys.get(i + 1).copied().unwrap_or(hi);
            ext.push((*s, end, starts[s].clone()));
        }
        Modules { ext }
    }

    /// `#MODULE+OFF` for real address `r`, if a module holds it.
    pub fn at_real(&self, r: u64) -> Option<String> {
        let i = self.ext.partition_point(|e| e.0 <= r);
        if i == 0 {
            return None;
        }
        let (s, end, n) = &self.ext[i - 1];
        (r < *end).then(|| format!("{n}+{:X}", r - s))
    }

    /// Where `va` is: a V=R address by module, else the address in hex.
    pub fn where_(&self, va: u64) -> String {
        names::where_(self, va)
    }

    pub fn len(&self) -> usize {
        self.ext.len()
    }

    pub fn is_empty(&self) -> bool {
        self.ext.is_empty()
    }
}

impl Symbols for Modules {
    /// A V=R address by the bundle's map.
    fn name(&self, va: u64) -> Option<String> {
        (va >> 32 == 0x8000).then(|| self.at_real(va & 0xFFFF_FFFF)).flatten()
    }
}

/// `NAME+offset (address)` for `va`, by the module head at or below it in its segment: a
/// 16-byte aligned start whose first byte is 5B, 6F or 97, with a `10 7B name` block at +4, +6,
/// +8, +A or +E. The bare address when none is found within 64 KB below.
pub fn module_at(cpu: &Cpu, va: VirtualAddress) -> String {
    let segment_start = va.bits() & !0xFFFF;
    let mut start = va.bits() & !0xF;
    for _ in 0..0x1000 {
        if let Some(head) = cpu.peek(VirtualAddress::new(start), 0x18) {
            if matches!(head[0], 0x5B | 0x6F | 0x97) {
                for k in [4usize, 6, 8, 0xA, 0xE] {
                    if head[k] == 0x10 && head[k + 1] == 0x7B {
                        let name = trim(&ebcdic(&head[k + 2..(k + 10).min(head.len())])).to_string();
                        if !name.is_empty() {
                            return format!("{name}+{:X} ({va})", va.bits() - start);
                        }
                    }
                }
            }
        }
        if start <= segment_start {
            break;
        }
        start -= 16;
    }
    va.to_string()
}

#[cfg(test)]
mod build_year_tests {
    /// A module head as the bundle carries it: `6F 00 00 16 10 '#name   ' 40 40 'yy.ddd' 00`
    /// (code page 037 bytes written out).
    fn head(name: &[u8], stamp: &[u8]) -> Vec<u8> {
        let mut v = vec![0x6F, 0x00, 0x00, 0x16, 0x10];
        v.extend_from_slice(name);
        v.extend([0x40, 0x40]);
        v.extend_from_slice(stamp);
        v.push(0x00);
        v
    }

    #[test]
    fn the_modules_build_year_is_the_most_common_stamp() {
        let name = |c: u8| [0x7B, c, c, c, c, c, c, 0x40]; // '#AAAAAA ', '#BBBBBB ', ...
        let (s92_202, s92_166, s91_300) = ([0xF9, 0xF2, 0x4B, 0xF2, 0xF0, 0xF2], [0xF9, 0xF2, 0x4B, 0xF1, 0xF6, 0xF6], [0xF9, 0xF1, 0x4B, 0xF3, 0xF0, 0xF0]);
        let mut b = vec![0u8; 0x40];
        b.extend(head(&name(0xC1), &s92_202));
        b.extend(vec![0u8; 0x20]);
        b.extend(head(&name(0xC2), &s92_166));
        b.extend(head(&name(0xC3), &s91_300));
        assert_eq!(super::Modules::build_year(&b), Some(92));
        assert_eq!(super::Modules::build_year(&[0u8; 64]), None);
    }
}
