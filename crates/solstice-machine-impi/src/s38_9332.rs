//! The System/38's 9332/9335 DASD subsystem: the I/O processor at OU X'96' (the machine
//! configuration record's `IOP 0101`) and its actuators on strings 1 and 2, at OU X'C0'-X'C7' and
//! X'C8'-X'CF': each 9332 model 400 (`93320101 400`, `93320102 400`) or 9335 model B01 (`93350101
//! B01`, `93350102 B01`: [`Disk`]) two of them, C0 and C1, C2 and C3, and so on, each over a block
//! image (`storage/9332-C0.img`, `storage/9332-C1.img`, ... or `9335-C0.img`, ...).  The machine
//! configuration record says which the system expects: the Service Library's names a 9332 at C0
//! and C1, and MCR Update makes it the 9335 and adds the rest.  MCR Update gives string 1's
//! actuators command registers B0 + 2n, data register C0 and header registers C8 + n, and string
//! 2's E0 + 2n, F0 and F8 + n, all behind IOP X'96'; strings 3 and 4 (X'E0'-X'EF') are IOP X'97''s,
//! for which it proposes no registers, and are not modelled.
//!
//! The subsystem's own microcode (the IOP's, the adapter's, the drives') is loaded by the VMC and
//! is not run: the units here answer at the level the VMC's storage management sees, command by
//! command as its 9332/9335 start-up, its auxiliary storage initialization and its page I/O issue
//! them; anything else stops the run naming the FOB, so nothing is guessed.  The SCA's part of the
//! start-up (the IOP's attachment status, command 34 on its IOCE overlay) is [`crate::s38::Sca`]'s
//! [`crate::s38::Ioce`].
//!
//! * **Blocks.**  A block is a 512-byte page and its 8-byte header (as the 62PC's 520-byte
//!   sector), addressed by its relative block number; the image is the blocks
//!   in that order, 520 bytes each, sparse: [`BlockImage`].  The VMC's device-type table gives a
//!   9332 actuator 391,168 pages and a 9335 actuator 835,792; its start-up reads the block
//!   holding its last-data-sector pattern past them (X'05F80D', X'0CC0E3'), so the image holds
//!   [`Disk::blocks`].
//! * **The header** travels through the I/O resolved address register eight above the data
//!   register plus the actuator's device address (the MCR's header register less its data
//!   register: X'C8' - X'C0' for OU C0), which the AOB before the FOB loads, one 8-byte entry a
//!   block.
//! * **The wrap test.**  The start-up sends ten pages to the actuator's OU with 59 and wants them
//!   back with 5A: the pages go to the IOP's buffer and come back from it.

use std::collections::BTreeMap;

use solstice_cpu_impi::address::VirtualAddress;
use solstice_cpu_impi::system::{Bstat, ChannelIo, ChannelStop};

use crate::s38::FobData;

/// The disk whose actuators the subsystem holds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Disk {
    /// The 9332 model 400: two actuators of 200 MB.
    #[default]
    D9332,
    /// The 9335 model B01: two actuators of 428 MB.
    D9335,
}

impl Disk {
    pub const ALL: [Disk; 2] = [Disk::D9332, Disk::D9335];

    /// The machine type, as the files and the messages name it.
    pub fn name(self) -> &'static str {
        match self {
            Disk::D9332 => "9332",
            Disk::D9335 => "9335",
        }
    }

    /// The model the machine configuration record names.
    pub fn model(self) -> &'static str {
        match self {
            Disk::D9332 => "400",
            Disk::D9335 => "B01",
        }
    }

    /// The pages the VMC's device-type table gives an actuator (forms 04 and 05).
    pub fn pages(self) -> u32 {
        match self {
            Disk::D9332 => 391_168,
            Disk::D9335 => 835_792,
        }
    }

    /// The block of the last-data-sector pattern, which the initialization writes and the
    /// start-up reads: past the pages.
    pub fn last_data_sector(self) -> u32 {
        match self {
            Disk::D9332 => 0x05_F80D,
            Disk::D9335 => 0x0C_C0E3,
        }
    }

    /// The blocks of an actuator's image: its pages and the blocks past them up to the
    /// last-data-sector pattern's, to the next sixteen.
    pub fn blocks(self) -> u32 {
        (self.last_data_sector() | 0xF) + 1
    }

    /// The file of the actuator at OU `ou` in a machine's storage: `9332-C0.img`.
    pub fn file(self, ou: u8) -> String {
        format!("{}-{ou:02X}.img", self.name())
    }
}

/// The 9332/9335 subsystem: the IOP and its actuators.
#[derive(Clone, Debug, Default)]
pub struct Dfc {
    pub disk: Disk,
    /// The IOP at OU X'96', strings 1 and 2's.
    pub iop: Iop,
    /// The IOP at OU X'97', strings 3 and 4's: there when an actuator is at X'E0'-X'EF'.
    pub iop2: Iop,
    pub actuators: Vec<Actuator>,
}

impl Dfc {
    /// The OUs an actuator can be at: strings 1 and 2, X'C0'-X'CF', behind the IOP at X'96', and
    /// strings 3 and 4, X'E0'-X'EF', behind the one at X'97' (Models 400, 600 and 700: MCR Update proposes
    /// their registers only there); a unit's two actuators at an even OU and the one after it.
    pub const ACTUATORS: [u8; 32] = [
        0xC0, 0xC1, 0xC2, 0xC3, 0xC4, 0xC5, 0xC6, 0xC7, 0xC8, 0xC9, 0xCA, 0xCB, 0xCC, 0xCD, 0xCE, 0xCF, //
        0xE0, 0xE1, 0xE2, 0xE3, 0xE4, 0xE5, 0xE6, 0xE7, 0xE8, 0xE9, 0xEA, 0xEB, 0xEC, 0xED, 0xEE, 0xEF,
    ];

    /// The IOP and the actuators of `disk` at the OUs `actuators` name, each over its image, in
    /// OU order.  An OU not one of [`Self::ACTUATORS`], or one named twice, is refused.
    pub fn new(disk: Disk, actuators: Vec<(u8, BlockImage)>) -> Result<Dfc, String> {
        let mut actuators = actuators;
        actuators.sort_by_key(|(ou, _)| *ou);
        if let Some((ou, _)) = actuators.iter().find(|(ou, _)| !Self::ACTUATORS.contains(ou)) {
            return Err(format!("{}: no actuator at OU {ou:02X} (strings 1-4, OU C0-CF and E0-EF)", disk.name()));
        }
        if let Some(w) = actuators.windows(2).find(|w| w[0].0 == w[1].0) {
            return Err(format!("{}: OU {:02X} named twice", disk.name(), w[0].0));
        }
        Ok(Dfc { disk, iop: Iop::default(), iop2: Iop::default(), actuators: actuators.into_iter().map(|(ou, image)| Actuator::new(disk, ou, image)).collect() })
    }

    /// The IOP and a 9332 model 400's two actuators at OU C0 and C1 over `images`.
    pub fn model_400(images: [BlockImage; 2]) -> Dfc {
        let [c0, c1] = images;
        Self::new(Disk::D9332, vec![(0xC0, c0), (0xC1, c1)]).expect("C0 and C1")
    }

    /// The IOP and a 9335 model B01's two actuators at OU C0 and C1 over `images`.
    pub fn model_b01(images: [BlockImage; 2]) -> Dfc {
        let [c0, c1] = images;
        Self::new(Disk::D9335, vec![(0xC0, c0), (0xC1, c1)]).expect("C0 and C1")
    }

    /// The IOP's MCR byte +1, the first parameter byte of the SCA's IOCE calls for it: its
    /// diagnostic device address, X'17' for the IOP at X'96' and X'16' for the one at X'97'.
    pub const IOP_ID: u8 = 0x17;
    pub const IOP2_ID: u8 = 0x16;
    /// The status call's request byte.
    pub const STATUS_REQUEST: u8 = 0x03;

    /// The attachment status the IOP reports through the SCA: the start-up builds a unit map
    /// from it, unit k's bit from the {byte, bit} pair k of the IOP's description (units 1-4 at
    /// byte X'15' bits 0-3, 5-8 at byte X'14'), and compares it with the description's expected
    /// map X'5E' (units 2, 4, 5, 6, 7); a mismatch fails the IOP.  So bytes X'14' = E0 and
    /// X'15' = 50, the rest zero.
    pub fn attachment_status() -> Vec<u8> {
        let mut st = vec![0u8; 0x20];
        st[0x14] = 0xE0;
        st[0x15] = 0x50;
        st
    }

    /// The SCA told the IOP's attachment status.
    /// The second IOP's the same as the first's (`DFCASCA1`'s blocks for the two differ only in
    /// a byte the status does not touch).
    pub fn attach(&self, sca: &mut crate::s38::Sca) {
        sca.ioce.status.push(((Self::IOP_ID, Self::STATUS_REQUEST), Self::attachment_status()));
        if self.has_second_iop() {
            sca.ioce.status.push(((Self::IOP2_ID, Self::STATUS_REQUEST), Self::attachment_status()));
        }
    }

    /// Whether the IOP at X'97' is there: an actuator on string 3 or 4.
    pub fn has_second_iop(&self) -> bool {
        self.actuators.iter().any(|a| a.ou >= 0xE0)
    }

    /// Whether OU `ou` is one of the subsystem's units.
    pub fn has(&self, ou: u8) -> bool {
        ou == Iop::OU || ou == Iop::OU2 && self.has_second_iop() || self.actuators.iter().any(|a| a.ou == ou)
    }

    pub fn fob(&mut self, fob: &FobData, io: &mut dyn ChannelIo) -> Result<Bstat, ChannelStop> {
        if fob.ou == Iop::OU {
            return self.iop.fob(Iop::OU, fob, io);
        }
        if fob.ou == Iop::OU2 && self.has_second_iop() {
            return self.iop2.fob(Iop::OU2, fob, io);
        }
        let Dfc { iop, iop2, actuators, .. } = self;
        let a = actuators.iter_mut().find(|a| a.ou == fob.ou).ok_or_else(|| ChannelStop(format!("9332/9335: no actuator at OU {:02X}", fob.ou)))?;
        let iop = if a.ou >= 0xE0 { iop2 } else { iop };
        a.fob(fob, iop, io)
    }
}

/// The page addresses of the ALE stack at `at` (SC21-9037-03 p.7-33: 8-byte ALEs, type C3,
/// control X'80' on the last), as many as `pages` when the stack runs on past them.  The IOP's
/// code arrives as one chain of more than a hundred pages.
fn ale_stack(at: VirtualAddress, pages: usize, io: &mut dyn ChannelIo, what: &str) -> Result<Vec<VirtualAddress>, ChannelStop> {
    let mut out = Vec::new();
    for k in 0..512u64 {
        let ale = io.read(at + 8 * k, 8)?;
        if ale[0] != 0xC3 {
            return Err(ChannelStop(format!("{what}: the ALE at {} has type {:02X}, not C3", at + 8 * k, ale[0])));
        }
        out.push(VirtualAddress::new(ale[2..8].iter().fold(0u64, |a, b| a << 8 | *b as u64)));
        if ale[1] & 0x80 != 0 || out.len() == pages {
            return Ok(out);
        }
    }
    Err(ChannelStop(format!("{what}: the ALE stack at {at} has no last element in 512")))
}

/// The FOB's pages: its ALE stack's, `pages` of them, or without page chaining as many 512-byte
/// pages running on from its data address.
pub(crate) fn pages(fob: &FobData, pages: usize, io: &mut dyn ChannelIo, what: &str) -> Result<Vec<VirtualAddress>, ChannelStop> {
    if fob.page_chaining() {
        ale_stack(fob.address, pages, io, what)
    } else {
        Ok((0..pages as u64).map(|k| fob.address + 512 * k).collect())
    }
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|b| format!("{b:02x}")).collect()
}

/// An IOP, OU X'96' (or X'97').  Its commands complete; the code and data the start-up sends it (19) are
/// kept by load address, not run.
#[derive(Clone, Debug, Default)]
pub struct Iop {
    /// The last commands taken: (command, command/response).
    pub commands: crate::s38::CommandLog<(u8, [u8; 6])>,
    /// What 19 sent, by its load address.
    pub loads: BTreeMap<u32, Vec<u8>>,
    /// The pages the last wrap test's 59 sent.
    pub wrap: Vec<Vec<u8>>,
}

impl Iop {
    pub const OU: u8 = 0x96;
    /// The second IOP's, strings 3 and 4.
    pub const OU2: u8 = 0x97;
    /// 19: a transfer into the IOP's store: cmd/resp A-C the load address, E-F the length less
    /// one; the data page-chained.
    pub const LOAD: u8 = 0x19;
    /// The start-up's other commands, in its order, each with no data or a configuration block:
    /// 0C (A-E the MCR's string, command and data registers), 3C and 4C (A-C a load address: the
    /// code there started), 42, 74 (the adapter's code), 29 (16 bytes a device), 39 (the
    /// string).  Taken, recorded.
    pub const TAKEN: [u8; 7] = [0x0C, 0x3C, 0x4C, 0x42, 0x74, 0x29, 0x39];

    fn fob(&mut self, ou: u8, fob: &FobData, io: &mut dyn ChannelIo) -> Result<Bstat, ChannelStop> {
        let r = fob.command_response;
        if fob.command == Self::LOAD {
            let at = u32::from_be_bytes([0, r[0], r[1], r[2]]);
            let n = usize::from(u16::from_be_bytes([r[4], r[5]])) + 1;
            // SM1's start-up page-chains each load (control X'8C'); the VMC's sends the first
            // from one buffer (X'88')
            let data = if fob.page_chaining() {
                let p = pages(fob, (n + 511) / 512, io, "9332/9335 IOP load")?;
                crate::s38::gather(io, &p, n, "9332/9335 IOP load")?
            } else {
                io.read(fob.address, n)?
            };
            if io.tracing() {
                io.trace(&format!("9332/9335 IOP OU {ou:02X}: load (19) of {n} bytes at X'{at:06X}', cmd/resp {}: kept, not run", hex(&r)));
            }
            self.loads.insert(at, data);
        } else if Self::TAKEN.contains(&fob.command) {
            if io.tracing() {
                io.trace(&format!("9332/9335 IOP OU {ou:02X}: command {:02X}, cmd/resp {}: taken", fob.command, hex(&r)));
            }
        } else {
            return Err(ChannelStop(format!("9332/9335 IOP (OU {ou:02X}) command {:02X} (control {:02X}, data {}, cmd/resp {}): not modelled yet", fob.command, fob.control, fob.address, hex(&r))));
        }
        self.commands.push((fob.command, r));
        Ok(Bstat::COMPLETE)
    }
}

/// An actuator's blocks (a 9332's or 9335's, or a 3370's): [`Self::BLOCK`] bytes each, kept as
/// the ones written (a block never written reads as zeros), and stored back to `path` block by
/// block.
#[derive(Clone, Debug, Default)]
pub struct BlockImage {
    pub path: Option<std::path::PathBuf>,
    pub blocks: BTreeMap<u32, Vec<u8>>,
    /// The file at `path`, held while the machine has the actuator
    /// ([`crate::s38::HeldFile`]).
    pub held: Option<crate::s38::HeldFile>,
}

impl BlockImage {
    pub const HEADER: usize = 8;
    pub const DATA: usize = 512;
    pub const BLOCK: usize = Self::HEADER + Self::DATA;

    /// The image of one of `disk`'s actuators at `path`, made when it does not exist as a new
    /// actuator: every block zero, sparse.
    ///
    /// The file is held while the actuator is ([`crate::s38::HeldFile`]): refused, `WouldBlock`,
    /// when another run holds it, before anything is written to it.
    pub fn open(path: &std::path::Path, disk: Disk) -> std::io::Result<BlockImage> {
        Self::open_blocks(path, disk.blocks())
    }

    /// The image at `path` of `blocks` blocks, made when it does not exist: every block zero,
    /// sparse.  Held as [`Self::open`] says (a 3370's actuator too): refused, `WouldBlock`, when
    /// another run holds it, before anything is written to it.
    pub fn open_blocks(path: &std::path::Path, blocks: u32) -> std::io::Result<BlockImage> {
        use std::io::Read;
        let len = u64::from(blocks) * Self::BLOCK as u64;
        if !path.exists() {
            std::fs::OpenOptions::new().write(true).create_new(true).open(path)?;
        }
        let held = crate::s38::HeldFile::hold(path)?;
        if held.file().metadata()?.len() < len {
            held.set_len(len)?;
        }
        // block by block: an actuator's file is hundreds of megabytes, nearly all of it holes
        let mut file = std::io::BufReader::with_capacity(Self::BLOCK * 1024, std::fs::File::open(path)?);
        let mut written = BTreeMap::new();
        let mut b = vec![0u8; Self::BLOCK];
        for n in 0..blocks {
            file.read_exact(&mut b)?;
            if b.iter().any(|x| *x != 0) {
                written.insert(n, b.clone());
            }
        }
        Ok(BlockImage { path: Some(path.to_path_buf()), blocks: written, held: Some(held) })
    }

    /// Block `n`, zeros when never written.
    pub fn block(&self, n: u32) -> Vec<u8> {
        self.blocks.get(&n).cloned().unwrap_or_else(|| vec![0; Self::BLOCK])
    }

    /// Block `n` written, and stored back to the file.
    pub fn put(&mut self, n: u32, b: Vec<u8>) -> std::io::Result<()> {
        if let Some(f) = &self.held {
            f.write_at(u64::from(n) * Self::BLOCK as u64, &b)?;
        }
        self.blocks.insert(n, b);
        Ok(())
    }
}

/// An actuator: its disk, its OU and its blocks.
#[derive(Clone, Debug)]
pub struct Actuator {
    pub disk: Disk,
    pub ou: u8,
    pub image: BlockImage,
    /// The last commands taken: (command, command/response).
    pub commands: crate::s38::CommandLog<(u8, [u8; 6])>,
}

impl Actuator {
    /// 01 write, 02 read: cmd/resp A the block count, D-F the first block.
    pub const WRITE: u8 = 0x01;
    pub const READ: u8 = 0x02;
    /// 22, chained after a write with the write's cmd/resp: a verify; nothing moves.
    pub const VERIFY: u8 = 0x22;
    /// 59 and 5A, the start-up's wrap test: cmd/resp A pages out to the IOP's buffer, and back.
    pub const WRAP_OUT: u8 = 0x59;
    pub const WRAP_IN: u8 = 0x5A;
    /// 56 (cmd/resp A-B a sub-function: 0301, 0300, 0000) and AC (A-C 02 08 01): the
    /// initialization's, before it writes the last block; no data.  Taken.
    pub const TAKEN: [u8; 2] = [0x56, 0xAC];
    /// 32, a 9335's: cmd/resp A blocks from D-F of the area outside its pages where the
    /// controller keeps its own microcode, which the VMC's start-up reads (one block, X'00000B')
    /// between two 56s to see what the controller holds before it sends it any.  That microcode
    /// is not run and none is kept, so the blocks read as never written: zeros, which name no
    /// microcode the VMC has, and it sends none.
    pub const RESERVED_READ: u8 = 0x32;

    pub fn new(disk: Disk, ou: u8, image: BlockImage) -> Actuator {
        Actuator { disk, ou, image, commands: Default::default() }
    }

    /// The header register, as `io_rar`'s distance above the data register: eight plus the
    /// actuator's device address on its string (0 for OU C0 and C8, 1 for C1 and C9, 7 for C7
    /// and CF), as MCR Update lays them out (C8 + n over data register C0, F8 + n over F0).
    pub fn header_register(&self) -> u8 {
        8 + (self.ou & 0x07)
    }

    fn fob(&mut self, fob: &FobData, iop: &mut Iop, io: &mut dyn ChannelIo) -> Result<Bstat, ChannelStop> {
        let r = fob.command_response;
        let what = format!("{} OU {:02X}", self.disk.name(), self.ou);
        match fob.command {
            Self::READ | Self::WRITE => {
                let count = usize::from(r[0]);
                let first = u32::from_be_bytes([0, r[3], r[4], r[5]]);
                if count == 0 || u64::from(first) + count as u64 > u64::from(self.disk.blocks()) {
                    return Err(ChannelStop(format!("{what}: {} of {count} blocks from {first:06X}: past the actuator (cmd/resp {})", if fob.command == Self::READ { "read" } else { "write" }, hex(&r))));
                }
                let p = pages(fob, count, io, &what)?;
                if p.len() < count {
                    return Err(ChannelStop(format!("{what}: {count} blocks, the page chain ends after {}", p.len())));
                }
                let headers = io.io_rar(self.header_register());
                for (k, &page) in p.iter().take(count).enumerate() {
                    let n = first + k as u32;
                    if fob.command == Self::READ {
                        let b = self.image.block(n);
                        if let Some(h) = headers {
                            io.write(h + 8 * k as u64, &b[..BlockImage::HEADER])?;
                        }
                        io.write(page, &b[BlockImage::HEADER..])?;
                    } else {
                        let mut b = match headers {
                            Some(h) => io.read(h + 8 * k as u64, BlockImage::HEADER)?,
                            None => vec![0; BlockImage::HEADER],
                        };
                        b.extend(io.read(page, BlockImage::DATA)?);
                        self.image.put(n, b).map_err(|e| ChannelStop(format!("{what}: the image: {e}")))?;
                    }
                }
                if io.tracing() {
                    io.trace(&format!("{what}: {} ({:02X}) {count} blocks from {first:06X}, cmd/resp {}", if fob.command == Self::READ { "read" } else { "write" }, fob.command, hex(&r)));
                }
            }
            Self::WRAP_OUT => {
                let n = usize::from(r[0]);
                let p = pages(fob, n, io, &what)?;
                iop.wrap = p.iter().take(n).map(|&a| io.read(a, BlockImage::DATA)).collect::<Result<_, _>>()?;
                if io.tracing() {
                    io.trace(&format!("{what}: wrap out (59) {n} pages to the IOP"));
                }
            }
            Self::WRAP_IN => {
                let n = usize::from(r[0]);
                let p = pages(fob, n, io, &what)?;
                for (&a, b) in p.iter().zip(iop.wrap.iter()).take(n) {
                    io.write(a, b)?;
                }
                if io.tracing() {
                    io.trace(&format!("{what}: wrap in (5A) {n} pages from the IOP"));
                }
            }
            Self::RESERVED_READ if self.disk == Disk::D9335 => {
                let n = usize::from(r[0]);
                let p = pages(fob, n, io, &what)?;
                for &a in p.iter().take(n) {
                    io.write(a, &[0; BlockImage::DATA])?;
                }
                if io.tracing() {
                    io.trace(&format!("{what}: read (32) of {n} blocks of the controller's microcode area, cmd/resp {}: none kept, zeros", hex(&r)));
                }
            }
            c if c == Self::VERIFY || Self::TAKEN.contains(&c) => {
                if io.tracing() {
                    io.trace(&format!("{what}: command {c:02X}, cmd/resp {}: taken", hex(&r)));
                }
            }
            c => return Err(ChannelStop(format!("{what} command {c:02X} (control {:02X}, data {}, cmd/resp {}): not modelled yet", fob.control, fob.address, hex(&r)))),
        }
        self.commands.push((fob.command, r));
        Ok(Bstat::COMPLETE)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An actuator's file is held while the actuator is: a second open is refused, by the same
    /// name or another (a hard link); a block written lands in the file through the hold; and the
    /// file opens again once the actuator is let go (#444).
    #[test]
    fn an_actuator_image_is_held_while_the_actuator_is() {
        let dir = std::env::temp_dir().join(format!("solstice-9332-lock-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (p, link) = (dir.join("9332-C0.img"), dir.join("other-9332-C0.img"));
        let mut img = BlockImage::open(&p, Disk::D9332).unwrap();
        std::fs::hard_link(&p, &link).unwrap();
        for again in [&p, &link] {
            let e = BlockImage::open(again, Disk::D9332).unwrap_err();
            assert_eq!(e.kind(), std::io::ErrorKind::WouldBlock, "{e}");
        }
        img.put(7, vec![0x3C; BlockImage::BLOCK]).unwrap();
        drop(img);
        let again = BlockImage::open(&link, Disk::D9332).expect("let go, the file opens by either name");
        assert_eq!(again.block(7), vec![0x3C; BlockImage::BLOCK], "the block landed in the file");
        drop(again);
        let _ = std::fs::remove_dir_all(&dir);
    }
    use std::collections::HashMap;

    /// Storage at its own addresses, and the I/O resolved address registers an AOB loaded.
    struct MemIo(Vec<u8>, HashMap<u8, u64>);
    impl ChannelIo for MemIo {
        fn steps(&self) -> solstice_cpu_impi::address::Step {
            solstice_cpu_impi::address::Step(0)
        }
        fn time(&self) -> u64 {
            0
        }
        fn read(&mut self, va: VirtualAddress, n: usize) -> Result<Vec<u8>, ChannelStop> {
            let a = va.bits() as usize;
            Ok(self.0[a..a + n].to_vec())
        }
        fn write(&mut self, va: VirtualAddress, data: &[u8]) -> Result<(), ChannelStop> {
            let a = va.bits() as usize;
            self.0[a..a + data.len()].copy_from_slice(data);
            Ok(())
        }
        fn tracing(&self) -> bool {
            false
        }
        fn trace(&mut self, _: &str) {}
        fn operator(&mut self, _: &str) {}
        fn io_rar(&mut self, plus: u8) -> Option<VirtualAddress> {
            self.1.get(&plus).map(|a| VirtualAddress::new(*a))
        }
    }

    const ALES: u64 = 0x1000;
    const PAGES: u64 = 0x10000;

    /// Storage with an ALE stack at [`ALES`] naming `n` pages from [`PAGES`], page k filled with
    /// `fill(k)`.
    fn io_with_pages(n: usize, fill: impl Fn(usize) -> u8) -> MemIo {
        let mut m = vec![0u8; PAGES as usize + 0x200 * 128];
        for k in 0..n {
            let e = ALES as usize + 8 * k;
            m[e] = 0xC3;
            m[e + 1] = if k == n - 1 { 0x80 } else { 0 };
            m[e + 2..e + 8].copy_from_slice(&(PAGES + 0x200 * k as u64).to_be_bytes()[2..]);
            let p = PAGES as usize + 0x200 * k;
            m[p..p + 0x200].fill(fill(k));
        }
        MemIo(m, HashMap::new())
    }

    fn fob(ou: u8, command: u8, control: u8, cr: [u8; 6]) -> FobData {
        FobData { at: VirtualAddress::new(0x800), ou, command, control, address: VirtualAddress::new(ALES), bytes: Vec::new(), command_response: cr }
    }

    fn page(io: &MemIo, k: usize) -> &[u8] {
        let p = PAGES as usize + 0x200 * k;
        &io.0[p..p + 0x200]
    }

    /// The start-up's IOP commands complete; a load of 113 chained pages (the IOP's code, longer
    /// than the 72MD's 64-ALE stacks) and one from a single buffer are kept by their addresses; a
    /// command not seen stops, named.
    #[test]
    fn the_iop_takes_the_start_up_and_keeps_its_loads() {
        let mut d = Dfc::model_400([BlockImage::default(), BlockImage::default()]);
        let mut io = io_with_pages(113, |k| k as u8);
        assert_eq!(d.fob(&fob(0x96, Iop::LOAD, 0x8C, [0x00, 0x10, 0x00, 0x00, 0xE1, 0xFF]), &mut io), Ok(Bstat::COMPLETE));
        let got = &d.iop.loads[&0x1000];
        assert_eq!(got.len(), 0xE200);
        assert!(got.chunks(0x200).enumerate().all(|(k, p)| p.iter().all(|b| *b == k as u8)));
        for c in Iop::TAKEN {
            assert_eq!(d.fob(&fob(0x96, c, 0x80, [0; 6]), &mut io), Ok(Bstat::COMPLETE), "{c:02X}");
        }
        // a load from one buffer, no page chaining (the VMC's first)
        let mut one = fob(0x96, Iop::LOAD, 0x88, [0x00, 0x08, 0x00, 0x00, 0x15, 0xFF]);
        one.address = VirtualAddress::new(PAGES);
        assert_eq!(d.fob(&one, &mut io), Ok(Bstat::COMPLETE));
        assert_eq!(d.iop.loads[&0x800], io.0[PAGES as usize..PAGES as usize + 0x1600].to_vec());
        let stop = d.fob(&fob(0x96, 0x2A, 0x80, [0; 6]), &mut io).unwrap_err();
        assert!(stop.0.contains("9332/9335 IOP (OU 96) command 2A"), "{}", stop.0);
    }

    /// The wrap test: what 59 sends to an actuator's OU, 5A brings back.
    #[test]
    fn the_wrap_test_returns_what_it_sent() {
        let mut d = Dfc::model_400([BlockImage::default(), BlockImage::default()]);
        let mut io = io_with_pages(10, |k| 0x40 + k as u8);
        assert_eq!(d.fob(&fob(0xC0, Actuator::WRAP_OUT, 0x8E, [10, 0, 0, 0, 0, 0]), &mut io), Ok(Bstat::COMPLETE));
        for k in 0..10 {
            let p = PAGES as usize + 0x200 * k;
            io.0[p..p + 0x200].fill(0);
        }
        assert_eq!(d.fob(&fob(0xC0, Actuator::WRAP_IN, 0x8E, [10, 0, 0, 0, 0, 0]), &mut io), Ok(Bstat::COMPLETE));
        assert!((0..10).all(|k| page(&io, k).iter().all(|b| *b == 0x40 + k as u8)));
    }

    /// Blocks by relative block number, each header through the actuator's register (eight above
    /// the data register for OU C0, nine for C1); a transfer past the actuator stops; the image is
    /// sparse on disk and opens again as written.
    #[test]
    fn blocks_go_by_relative_number_with_their_headers() {
        let dir = std::env::temp_dir().join(format!("solstice-9332-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (p0, p1) = (dir.join("9332-C0.img"), dir.join("9332-C1.img"));
        let mut d = Dfc::model_400([BlockImage::open(&p0, Disk::D9332).unwrap(), BlockImage::open(&p1, Disk::D9332).unwrap()]);
        assert_eq!(std::fs::metadata(&p0).unwrap().len(), 0x05_F810 * 520);
        let mut io = io_with_pages(2, |k| 0xA1 + k as u8);
        io.1.insert(9, 0x900);
        io.0[0x900..0x910].copy_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16]);
        assert_eq!(d.actuators[1].header_register(), 9);
        assert_eq!(d.fob(&fob(0xC1, Actuator::WRITE, 0x8E, [2, 0, 0, 0x05, 0xF7, 0xFE]), &mut io), Ok(Bstat::COMPLETE));
        assert_eq!(d.fob(&fob(0xC1, Actuator::VERIFY, 0x80, [2, 0, 0, 0x05, 0xF7, 0xFE]), &mut io), Ok(Bstat::COMPLETE));
        io.0[0x900..0x910].fill(0);
        io.0[PAGES as usize..PAGES as usize + 0x400].fill(0);
        assert_eq!(d.fob(&fob(0xC1, Actuator::READ, 0x8E, [2, 0, 0, 0x05, 0xF7, 0xFE]), &mut io), Ok(Bstat::COMPLETE));
        assert_eq!(io.0[0x908..0x910], [9, 10, 11, 12, 13, 14, 15, 16]);
        assert!(page(&io, 1).iter().all(|b| *b == 0xA2));
        assert!(d.actuators[0].image.blocks.is_empty(), "the other actuator untouched");
        let stop = d.fob(&fob(0xC1, Actuator::READ, 0x8E, [2, 0, 0, 0x05, 0xF8, 0x0F]), &mut io).unwrap_err();
        assert!(stop.0.contains("past the actuator"), "{}", stop.0);
        // the subsystem let go of its files (as an IPL's end does): opened again as written
        drop(d);
        let again = BlockImage::open(&p1, Disk::D9332).unwrap();
        assert_eq!(again.blocks.keys().copied().collect::<Vec<_>>(), [0x05_F7FE, 0x05_F7FF]);
        assert_eq!(again.block(0x05_F7FF)[..8], [9, 10, 11, 12, 13, 14, 15, 16]);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A 9335 model B01's actuators hold 835,792 pages and the blocks to the last-data-sector
    /// pattern's at X'0CC0E3', each under its own name; the block past a 9332's end is one of
    /// theirs, and the one past their own stops.
    #[test]
    fn a_9335s_actuators_are_larger() {
        assert_eq!((Disk::D9332.blocks(), Disk::D9335.blocks()), (0x05_F810, 0x0C_C0F0));
        assert!(Disk::ALL.iter().all(|d| d.pages() <= d.last_data_sector() && d.last_data_sector() < d.blocks()));
        assert_eq!((Disk::D9335.file(0xC0), Disk::D9332.file(0xC1)), ("9335-C0.img".to_string(), "9332-C1.img".to_string()));
        let mut d = Dfc::model_b01([BlockImage::default(), BlockImage::default()]);
        let mut io = io_with_pages(1, |_| 0x5A);
        io.1.insert(8, 0x900);
        io.0[0x900..0x908].fill(0xAA);
        assert_eq!(d.fob(&fob(0xC0, Actuator::WRITE, 0x8E, [1, 0, 0, 0x0C, 0xC0, 0xE3]), &mut io), Ok(Bstat::COMPLETE));
        assert_eq!(d.actuators[0].image.block(0x0C_C0E3)[..9], [0xAA, 0xAA, 0xAA, 0xAA, 0xAA, 0xAA, 0xAA, 0xAA, 0x5A]);
        let stop = d.fob(&fob(0xC0, Actuator::READ, 0x8E, [1, 0, 0, 0x0C, 0xC0, 0xF0]), &mut io).unwrap_err();
        assert!(stop.0.contains("9335 OU C0") && stop.0.contains("past the actuator"), "{}", stop.0);
        let stop = Dfc::model_400([BlockImage::default(), BlockImage::default()]).fob(&fob(0xC0, Actuator::READ, 0x8E, [1, 0, 0, 0x05, 0xF8, 0x10]), &mut io).unwrap_err();
        assert!(stop.0.contains("9332 OU C0"), "{}", stop.0);
    }

    /// Actuators on both strings: each OU writes its own image, its header through the register
    /// eight above the data register plus its place on its string (C8 the first on string 2,
    /// CF the last); an OU with no actuator is not the subsystem's, and an OU on no string or
    /// one named twice is refused.
    #[test]
    fn actuators_on_strings_1_and_2_take_their_own_blocks() {
        let ous = [0xC0, 0xC1, 0xC8, 0xCF];
        let mut d = Dfc::new(Disk::D9335, ous.iter().rev().map(|&ou| (ou, BlockImage::default())).collect()).unwrap();
        assert_eq!(d.actuators.iter().map(|a| a.ou).collect::<Vec<_>>(), ous, "in OU order");
        assert!(d.has(0x96) && d.has(0xC8) && d.has(0xCF) && !d.has(0xC2) && !d.has(0xE0) && !d.has(0x97));
        assert_eq!(d.actuators.iter().map(|a| a.header_register()).collect::<Vec<_>>(), [8, 9, 8, 15]);
        for (k, &ou) in ous.iter().enumerate() {
            let mut io = io_with_pages(1, |_| ou);
            let reg = 8 + (ou & 7);
            io.1.insert(reg, 0x900);
            io.0[0x900..0x908].fill(0x10 + k as u8);
            assert_eq!(d.fob(&fob(ou, Actuator::WRITE, 0x8E, [1, 0, 0, 0, 0, 5]), &mut io), Ok(Bstat::COMPLETE));
        }
        for (k, a) in d.actuators.iter().enumerate() {
            assert_eq!(a.image.block(5)[..9], [0x10 + k as u8; 8].iter().chain(&[a.ou]).copied().collect::<Vec<_>>()[..], "OU {:02X}", a.ou);
        }
        assert!(Dfc::new(Disk::D9335, vec![(0xD0, BlockImage::default())]).unwrap_err().contains("OU D0"));
        assert!(Dfc::new(Disk::D9335, vec![(0xF0, BlockImage::default())]).unwrap_err().contains("OU F0"));
        assert!(Dfc::new(Disk::D9332, vec![(0xC2, BlockImage::default()), (0xC2, BlockImage::default())]).unwrap_err().contains("named twice"));
    }

    /// Strings 3 and 4 (OU E0-EF) are the second IOP's, X'97': it is there only with one of
    /// their actuators, takes its own start-up commands, and keeps its own wrap buffer, so the
    /// wrap test on E0 does not see what C0's sent.  The SCA has its status too, under X'16'.
    #[test]
    fn strings_3_and_4_are_the_second_iops() {
        let ous = [0xC0, 0xC1, 0xE0, 0xE1, 0xE8, 0xEF];
        let mut d = Dfc::new(Disk::D9335, ous.iter().map(|&ou| (ou, BlockImage::default())).collect()).unwrap();
        assert!(d.has_second_iop() && d.has(0x97) && d.has(0xE8) && d.has(0xEF) && !d.has(0xE2));
        assert_eq!(d.actuators.iter().map(|a| a.header_register()).collect::<Vec<_>>(), [8, 9, 8, 9, 8, 15]);
        let mut io = io_with_pages(1, |_| 0);
        assert_eq!(d.fob(&fob(0x97, 0x42, 0x80, [0; 6]), &mut io), Ok(Bstat::COMPLETE));
        assert_eq!((d.iop.commands.len(), d.iop2.commands.len()), (0, 1));
        let mut io = io_with_pages(1, |_| 0xC0);
        assert_eq!(d.fob(&fob(0xC0, Actuator::WRAP_OUT, 0x8E, [1, 0, 0, 0, 0, 0]), &mut io), Ok(Bstat::COMPLETE));
        let mut io = io_with_pages(1, |_| 0xE0);
        assert_eq!(d.fob(&fob(0xE0, Actuator::WRAP_OUT, 0x8E, [1, 0, 0, 0, 0, 0]), &mut io), Ok(Bstat::COMPLETE));
        assert!(d.iop.wrap[0].iter().all(|b| *b == 0xC0) && d.iop2.wrap[0].iter().all(|b| *b == 0xE0));
        for (k, ou) in [(0usize, 0xE8u8), (1, 0xEF)] {
            let mut io = io_with_pages(1, |_| ou);
            io.1.insert(8 + (ou & 7), 0x900);
            io.0[0x900..0x908].fill(0x20 + k as u8);
            assert_eq!(d.fob(&fob(ou, Actuator::WRITE, 0x8E, [1, 0, 0, 0, 0, 7]), &mut io), Ok(Bstat::COMPLETE));
        }
        assert_eq!(d.actuators[4].image.block(7)[..9], [0x20, 0x20, 0x20, 0x20, 0x20, 0x20, 0x20, 0x20, 0xE8]);
        assert_eq!(d.actuators[5].image.block(7)[..9], [0x21, 0x21, 0x21, 0x21, 0x21, 0x21, 0x21, 0x21, 0xEF]);
        let mut sca = crate::s38::Sca { ram2: vec![0; 0x10000], ..Default::default() };
        d.attach(&mut sca);
        assert_eq!(sca.ioce.status.iter().map(|(k, _)| *k).collect::<Vec<_>>(), [(Dfc::IOP_ID, Dfc::STATUS_REQUEST), (Dfc::IOP2_ID, Dfc::STATUS_REQUEST)]);
        let one = Dfc::model_b01([BlockImage::default(), BlockImage::default()]);
        assert!(!one.has(0x97));
        let stop = Dfc::model_b01([BlockImage::default(), BlockImage::default()]).fob(&fob(0x97, 0x42, 0x80, [0; 6]), &mut io_with_pages(1, |_| 0)).unwrap_err();
        assert!(stop.0.contains("no actuator at OU 97"), "{}", stop.0);
    }

    /// The VMC's start-up reads a block of a 9335 controller's microcode area (32): none is
    /// kept, so it reads as zeros and no actuator's block is touched.  A 9332 has no such
    /// command.
    #[test]
    fn a_9335s_microcode_area_reads_as_never_written() {
        let mut d = Dfc::model_b01([BlockImage::default(), BlockImage::default()]);
        let mut io = io_with_pages(1, |_| 0x77);
        let read = fob(0xC0, Actuator::RESERVED_READ, 0x8E, [1, 0, 0, 0, 0, 0x0B]);
        assert_eq!(d.fob(&read, &mut io), Ok(Bstat::COMPLETE));
        assert!(page(&io, 0).iter().all(|b| *b == 0));
        assert!(d.actuators[0].image.blocks.is_empty());
        let stop = Dfc::model_400([BlockImage::default(), BlockImage::default()]).fob(&read, &mut io).unwrap_err();
        assert!(stop.0.contains("9332 OU C0 command 32"), "{}", stop.0);
    }

    /// The SCA's IOCE status call leaves the declared IOP's status after its eight parameter
    /// bytes; the start-up's unit map from it, each unit's bit at the description's {byte, bit}
    /// (units 1-4 byte X'15' bits 0-3, units 5-8 byte X'14'), is the expected X'5E'.  An IOP
    /// with no status declared leaves RAM2 as it was.
    #[test]
    fn the_sca_reports_the_iops_attachment() {
        let mut sca = crate::s38::Sca { ram2: vec![0; 0x10000], ..Default::default() };
        Dfc::model_400([BlockImage::default(), BlockImage::default()]).attach(&mut sca);
        sca.ram2[0x1800..0x1804].copy_from_slice(&[Dfc::IOP_ID, Dfc::STATUS_REQUEST, 0x18, 0x02]);
        let mut io = MemIo(vec![0; 0x100], HashMap::new());
        let f = FobData { at: VirtualAddress::new(0), ou: 0x01, command: 0x34, control: 0x80, address: VirtualAddress::new(0), bytes: Vec::new(), command_response: [0x08, 0x01, 0x46, 0, 0, 0] };
        assert_eq!(sca.fob_for_test(&f, &mut io), Ok(Bstat::COMPLETE));
        let result = &sca.ram2[0x1800..0x1830];
        let pairs = [(0x15, 0), (0x15, 1), (0x15, 2), (0x15, 3), (0x14, 0), (0x14, 1), (0x14, 2), (0x14, 3)];
        let map = pairs.iter().enumerate().filter(|(_, (byte, bit))| result[8 + byte] & (0x80 >> bit) != 0).fold(0u8, |m, (k, _)| m | 0x80 >> k);
        assert_eq!(map, 0x5E);
        sca.ram2[0x1800..0x1830].fill(0);
        sca.ram2[0x1800..0x1804].copy_from_slice(&[0x18, Dfc::STATUS_REQUEST, 0x18, 0x02]);
        sca.fob_for_test(&f, &mut io).unwrap();
        assert!(sca.ram2[0x1804..0x1830].iter().all(|b| *b == 0), "another IOP: nothing attached");
    }
}
