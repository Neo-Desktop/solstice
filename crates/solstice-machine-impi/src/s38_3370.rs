//! The System/38's 3370 disks: a 3370's two actuators (A and B), each its own OU on a string of
//! the file processor attachment -- string 1 at OU X'C0'-X'C7', string 2 at X'C8'-X'CF' -- each
//! over an image: `storage/3370-C0.img`, `storage/3370-C1.img`, ... for a model 1,
//! `storage/3370-2-C0.img`, ... for a model 2.
//!
//! The attachment is the processor's own logic, not an I/O processor: there is no microcode to
//! load.  The actuators answer at the level the VMC's storage management sees, command by command
//! as its 3370 start-up, SM1's auxiliary storage initialization and the page I/O issue them;
//! anything else stops the run naming the FOB, so nothing is guessed.
//!
//! * **Geometry.**  A model 1 actuator (MCR models A11, B11) has 750 cylinders of data, a model 2
//!   (A12, B12) 958, each cylinder 12 heads of 64 IDs: 768 IDs, of which the VMC's storage keeps
//!   its pages in IDs 12-755 (744 a cylinder, the VMC's device-type table).  The cylinder after
//!   the data cylinders is the CE cylinder, which the start-up writes and reads back.
//! * **The address** in a data FOB's cmd/resp B-D: four bits of zero, the cylinder (ten bits), the
//!   ID within it (ten bits); cmd/resp A the block count (0 = 256: SM1's initialization writes a
//!   cylinder's 744 data blocks as 256, 256 and 232).  The image holds every ID of every
//!   cylinder, the data cylinders' and the CE cylinder's, in that order:
//!   [`Actuator::block_number`].
//! * **Blocks.**  A block is a 512-byte page and its 8-byte header, as on the 62PC and the 9332;
//!   the header travels through the I/O resolved address register eight above the data register
//!   plus the actuator's position on its string (the MCR's header register less its data
//!   register: X'C8' - X'C0' for OU C0), one 8-byte entry a block.
//! * **The status field and the buffer** travel through the same register as the headers: the
//!   start-up's AOB loads it (AOB+A eight plus the position) with the 8 bytes the VMC means, and
//!   the FOB's own data address is the 8 after them.  Write Buffer Byte (29) takes its 8 bytes
//!   there, Read Buffer Byte (2A) and the senses put theirs there (`#SMNFPSU` +26AC puts an
//!   actuator's registers at x430 for a 29, +2858 reads the sense at x434-x435; the AOB names
//!   x430, the FOB x438).  Without the register loaded the FOB's data address is used.
//! * **Sense.**  Read Sense (0A) puts the actuator's first status field in storage, eight bytes:
//!   0-3 the attachment's status (zeros: no condition), 4-7 four device sense bytes, chosen by
//!   number by the four bus-out bytes in cmd/resp C-F (`#U13370`'s help).  Read Attachment Sense
//!   (1A) gives the same field, bytes 4-7 as the last Read Sense left them.  The device's sense
//!   bytes are zeros but for the model: a model 2 has bits 6-7 of sense byte 1 and bit 1 (X'40')
//!   of sense byte 8 on, a model 1 none of them, which is what the VMC's start-up tests
//!   (`#SMNFPSU` +2830..+28B4: Read Sense, tag X'8F', bus-out 01 08 08 08), refusing an actuator
//!   whose bits disagree with its MCR model; a model 2 then takes CTLI tag X'88'.

use std::collections::BTreeMap;

use solstice_cpu_impi::system::{Bstat, ChannelIo, ChannelStop};

use crate::s38::FobData;
use crate::s38_9332::{pages, BlockImage};

fn hex(b: &[u8]) -> String {
    b.iter().map(|b| format!("{b:02x}")).collect()
}

/// A 3370 actuator's model: the MCR's A11/B11 (model 1) or A12/B12 (model 2).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Model {
    One,
    Two,
}

impl Model {
    /// The data cylinders: 750 (model 1) or 958 (model 2), the VMC's device-type table.
    pub fn cylinders(self) -> u32 {
        match self {
            Model::One => 750,
            Model::Two => 958,
        }
    }

    /// Its digit, as the files name it (a model 1's files have none).
    pub fn number(self) -> u8 {
        match self {
            Model::One => 1,
            Model::Two => 2,
        }
    }

    /// The device's sense bytes 0-31: zeros but for those that say the model.
    pub fn sense(self) -> [u8; 32] {
        let mut b = [0u8; 32];
        if self == Model::Two {
            b[1] = 0x03;
            b[8] = 0x40;
        }
        b
    }
}

/// The file processor attachment: the 3370 actuators on its strings.
#[derive(Clone, Debug, Default)]
pub struct Nfp {
    pub actuators: Vec<Actuator>,
    /// The attachment's buffer, 8 bytes a location, as Write Buffer Byte (29) leaves it.
    pub buffer: BTreeMap<u8, [u8; 8]>,
}

impl Nfp {
    /// The OUs an actuator can be at: strings 1 and 2, X'C0'-X'CF' (MCR Update puts a 3370 on
    /// no other string); a drive's actuators A and B at an even OU and the one after it.
    pub const OUS: [u8; 16] = [0xC0, 0xC1, 0xC2, 0xC3, 0xC4, 0xC5, 0xC6, 0xC7, 0xC8, 0xC9, 0xCA, 0xCB, 0xCC, 0xCD, 0xCE, 0xCF];

    /// Whether OU `ou` is one of the attachment's actuators.
    pub fn has(&self, ou: u8) -> bool {
        self.actuators.iter().any(|a| a.ou == ou)
    }

    pub fn fob(&mut self, fob: &FobData, io: &mut dyn ChannelIo) -> Result<Bstat, ChannelStop> {
        let Nfp { actuators, buffer } = self;
        let a = actuators.iter_mut().find(|a| a.ou == fob.ou).ok_or_else(|| ChannelStop(format!("3370: no actuator at OU {:02X}", fob.ou)))?;
        a.fob(fob, buffer, io)
    }
}

/// What a machine's storage declares at each drive's pair of OUs (an even OU and the next, on
/// strings 1 and 2), from which of the files exist (`exists`, by file name) and which OUs a
/// 9332's or 9335's files already hold (`held`, its machine type): the drive's model, or why it
/// is set aside.  A pair with no file is not named.
pub fn declared(exists: impl Fn(&str) -> bool, held: impl Fn(u8) -> Option<String>) -> Vec<(u8, Result<Model, String>)> {
    let mut drives = Vec::new();
    for a in Nfp::OUS.into_iter().step_by(2) {
        let models: Vec<Model> = [Model::One, Model::Two].into_iter().filter(|&m| [a, a + 1].iter().any(|&ou| exists(&Actuator::file(m, ou)))).collect();
        let d = match (&models[..], held(a).or_else(|| held(a + 1))) {
            ([], _) => continue,
            (_, Some(holder)) => Err(format!("the {holder} holds them (the files set aside)")),
            ([m], None) => Ok(*m),
            (_, None) => Err("files of a model 1 and of a model 2 there (both set aside)".to_string()),
        };
        drives.push((a, d));
    }
    drives
}

/// A 3370 actuator: its OU, its model and its blocks.
#[derive(Clone, Debug)]
pub struct Actuator {
    pub ou: u8,
    pub model: Model,
    pub image: BlockImage,
    /// The last commands taken but the data transfers (01, 02, 22): (command, command/response).
    pub commands: crate::s38::CommandLog<(u8, [u8; 6])>,
    /// The four device sense bytes the last Read Sense returned: bytes 4-7 of the status field.
    pub sensed: [u8; 4],
}

impl Actuator {
    /// IDs a cylinder: 12 heads of 64.
    pub const IDS: u32 = 768;
    /// 01 write, 02 read: header and data, with a seek; 1-256 blocks (a count of 0 is 256: SM1's
    /// initialization writes 256 at once, though `#U13370`'s help says 1-64).
    pub const WRITE: u8 = 0x01;
    pub const READ: u8 = 0x02;
    /// 22: verify, a read without transfer of 1-256 blocks; nothing moves.
    pub const VERIFY: u8 = 0x22;
    /// 1A: read attachment sense, the actuator's 8-byte status field.
    pub const ATTACHMENT_SENSE: u8 = 0x1A;
    /// 0A: read sense, four device sense bytes chosen by the tag (cmd/resp B) and the four bus-out
    /// bytes (C-F).
    pub const SENSE: u8 = 0x0A;
    /// 29: write buffer byte, eight bytes to the attachment's buffer at location cmd/resp A.
    pub const WRITE_BUFFER: u8 = 0x29;
    /// 2A: read buffer byte, the eight bytes at location cmd/resp A.
    pub const READ_BUFFER: u8 = 0x2A;
    /// 0C (immediate write buffer: the string identifier and registers), 69 (CTLI: a tag, cmd/resp
    /// B, and bus-out, C-F, on the device interface), 04 (reset), 1C (rezero), 3C (seek): no data
    /// moves.  Taken.
    pub const TAKEN: [u8; 5] = [0x0C, 0x69, 0x04, 0x1C, 0x3C];

    pub fn new(ou: u8, model: Model, image: BlockImage) -> Actuator {
        Actuator { ou, model, image, commands: Default::default(), sensed: [0; 4] }
    }

    /// The file of a `model` actuator at OU `ou` in a machine's storage: `3370-C0.img` (model 1),
    /// `3370-2-C0.img` (model 2).
    pub fn file(model: Model, ou: u8) -> String {
        match model {
            Model::One => format!("3370-{ou:02X}.img"),
            m => format!("3370-{}-{ou:02X}.img", m.number()),
        }
    }

    /// The image's blocks: every ID of the data cylinders and the CE cylinder.
    pub fn blocks(model: Model) -> u32 {
        (model.cylinders() + 1) * Self::IDS
    }

    /// The block in the image of cylinder `cylinder`, ID `id`.
    pub fn block_number(cylinder: u32, id: u32) -> u32 {
        cylinder * Self::IDS + id
    }

    /// A data FOB's blocks: (count, cylinder, ID) from cmd/resp A-D, refused when they are not all
    /// on one cylinder of the actuator (the CE cylinder included).
    fn extent(&self, r: &[u8; 6], name: &str, what: &str) -> Result<(usize, u32, u32), ChannelStop> {
        let count = if r[0] == 0 { 256 } else { usize::from(r[0]) };
        let address = u32::from_be_bytes([0, r[1], r[2], r[3]]);
        let (cylinder, id) = (address >> 10 & 0x3FF, address & 0x3FF);
        if address >> 20 != 0 || cylinder > self.model.cylinders() || id as usize + count > Self::IDS as usize {
            return Err(ChannelStop(format!("{what}: {name} of {count} blocks from cylinder {cylinder} ID {id} (cmd/resp {}): not on the actuator", hex(r))));
        }
        Ok((count, cylinder, id))
    }

    /// The image at `path` of a `model` actuator, made when it does not exist; refused when the
    /// file is longer than one (a model 2's image under a model 1's name, say).
    pub fn open(path: &std::path::Path, model: Model) -> std::io::Result<BlockImage> {
        Self::fits(path, model)?;
        BlockImage::open_blocks(path, Self::blocks(model))
    }

    /// Whether the file at `path`, if there is one, can be a `model` actuator's: not longer.
    fn fits(path: &std::path::Path, model: Model) -> std::io::Result<()> {
        let len = u64::from(Self::blocks(model)) * BlockImage::BLOCK as u64;
        if path.exists() && std::fs::metadata(path)?.len() > len {
            return Err(std::io::Error::new(std::io::ErrorKind::Other, format!("{} bytes, longer than a model {} actuator's {len}", std::fs::metadata(path)?.len(), model.number())));
        }
        Ok(())
    }

    /// The two actuators of the `model` drive at OU `a` and `a + 1`, over their files in
    /// `storage`; the whole drive refused, naming the file, when either's is, and neither file
    /// made or lengthened then: half a drive is not attached.  A file another run holds is
    /// refused `WouldBlock` ([`crate::s38::HeldFile`]), as a 9332's actuator is.
    pub fn open_drive(storage: &std::path::Path, a: u8, model: Model) -> std::io::Result<[Actuator; 2]> {
        // the file named, unless the refusal names it already (another run holds it)
        let named = |p: &std::path::Path, e: std::io::Error| match e.kind() {
            std::io::ErrorKind::WouldBlock => e,
            kind => std::io::Error::new(kind, format!("{}: {e}", p.display())),
        };
        let files = [a, a + 1].map(|ou| (ou, storage.join(Self::file(model, ou))));
        for (_, p) in &files {
            Self::fits(p, model).map_err(|e| named(p, e))?;
        }
        let mut drive = Vec::new();
        for (ou, p) in &files {
            let image = BlockImage::open_blocks(p, Self::blocks(model)).map_err(|e| named(p, e))?;
            drive.push(Actuator::new(*ou, model, image));
        }
        Ok(drive.try_into().expect("two actuators"))
    }

    /// The header register, as `io_rar`'s distance above the data register: eight plus the
    /// actuator's position on its string.
    pub fn header_register(&self) -> u8 {
        8 + (self.ou & 0x07)
    }

    fn fob(&mut self, fob: &FobData, buffer: &mut BTreeMap<u8, [u8; 8]>, io: &mut dyn ChannelIo) -> Result<Bstat, ChannelStop> {
        let r = fob.command_response;
        let what = format!("3370 OU {:02X}", self.ou);
        match fob.command {
            Self::VERIFY => {
                let (count, cylinder, id) = self.extent(&r, "verify", &what)?;
                if io.tracing() {
                    io.trace(&format!("{what}: verify (22) {count} blocks from cylinder {cylinder} ID {id}: taken"));
                }
                return Ok(Bstat::COMPLETE);
            }
            Self::READ | Self::WRITE => {
                let name = if fob.command == Self::READ { "read" } else { "write" };
                let (count, cylinder, id) = self.extent(&r, name, &what)?;
                let p = pages(fob, count, io, &what)?;
                if p.len() < count {
                    return Err(ChannelStop(format!("{what}: {count} blocks, the page chain ends after {}", p.len())));
                }
                let first = Self::block_number(cylinder, id);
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
                    io.trace(&format!("{what}: {name} ({:02X}) {count} blocks from cylinder {cylinder} ID {id}, cmd/resp {}", fob.command, hex(&r)));
                }
                return Ok(Bstat::COMPLETE);
            }
            // The 8 bytes of these four go through the header register.  The VMC loads it with an
            // AOB ahead of every one: the start-up's ORE runs the AOB at its +20 first (#SMNFPSU
            // +0BB8), and so does the ERP's (#SMNERP +0688, AOB+A set from the actuator's place
            // before each FOB: +0570, +0682, +07C4).  The FOB's own address is the fallback only
            // for a register never loaded.
            Self::ATTACHMENT_SENSE | Self::SENSE => {
                let to = io.io_rar(self.header_register()).unwrap_or(fob.address);
                // the status field: no attachment condition, then the device sense bytes the
                // bus-out bytes name (Read Sense) or the last ones read (Read Attachment Sense)
                if fob.command == Self::SENSE {
                    let sense = self.model.sense();
                    self.sensed = [r[2], r[3], r[4], r[5]].map(|n| sense.get(usize::from(n)).copied().unwrap_or(0));
                }
                let mut field = [0u8; 8];
                field[4..].copy_from_slice(&self.sensed);
                io.write(to, &field)?;
                if io.tracing() {
                    io.trace(&format!("{what}: {} ({:02X}), cmd/resp {}: {} to {to}", if fob.command == Self::SENSE { "read sense" } else { "read attachment sense" }, fob.command, hex(&r), hex(&field)));
                }
            }
            Self::WRITE_BUFFER => {
                let data = match io.io_rar(self.header_register()) {
                    Some(at) => io.read(at, 8)?,
                    None if fob.control & 0x08 != 0 => io.read(fob.address, 8)?,
                    None => vec![0; 8],
                };
                buffer.insert(r[0], data.clone().try_into().expect("eight bytes"));
                if io.tracing() {
                    io.trace(&format!("{what}: write buffer byte (29) at X'{:02X}': {}", r[0], hex(&data)));
                }
            }
            Self::READ_BUFFER => {
                let data = buffer.get(&r[0]).copied().unwrap_or_default();
                let to = io.io_rar(self.header_register()).unwrap_or(fob.address);
                io.write(to, &data)?;
                if io.tracing() {
                    io.trace(&format!("{what}: read buffer byte (2A) at X'{:02X}': {}", r[0], hex(&data)));
                }
            }
            c if Self::TAKEN.contains(&c) => {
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
    use solstice_cpu_impi::address::VirtualAddress;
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
    const HEADERS: u64 = 0x3000;

    /// Storage with an ALE stack at [`ALES`] naming `n` pages from [`PAGES`], page k filled with
    /// `fill(k)`.
    fn io_with_pages(n: usize, fill: impl Fn(usize) -> u8) -> MemIo {
        let mut m = vec![0u8; PAGES as usize + 0x200 * n];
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

    fn drive() -> Nfp {
        Nfp { actuators: vec![Actuator::new(0xC0, Model::One, BlockImage::default()), Actuator::new(0xC1, Model::One, BlockImage::default())], ..Default::default() }
    }

    /// A data FOB's cmd/resp B-D: the cylinder above the ID, ten bits each.
    fn at(cylinder: u32, id: u32) -> [u8; 3] {
        let a = (cylinder << 10 | id).to_be_bytes();
        [a[1], a[2], a[3]]
    }

    /// Blocks go by cylinder and ID (storage management's page 744 is cylinder 1 ID 12), each
    /// header through the register eight above the data register plus the actuator's position
    /// (nine for OU C1); the CE cylinder past the data reads back what was written; a transfer
    /// off the cylinder or past the CE cylinder stops.
    #[test]
    fn blocks_go_by_cylinder_and_id_with_their_headers() {
        let mut d = drive();
        let mut io = io_with_pages(3, |k| 0xA1 + k as u8);
        io.1.insert(9, HEADERS);
        for k in 0..24 {
            io.0[HEADERS as usize + k] = k as u8;
        }
        let [b, c, e] = at(1, 12);
        assert_eq!([b, c, e], [0x00, 0x04, 0x0C]);
        assert_eq!(d.fob(&fob(0xC1, Actuator::WRITE, 0x8E, [3, b, c, e, 0, 0]), &mut io), Ok(Bstat::COMPLETE));
        assert_eq!(d.actuators[1].image.blocks.keys().copied().collect::<Vec<_>>(), [780, 781, 782]);
        assert_eq!(d.fob(&fob(0xC1, Actuator::VERIFY, 0x80, [3, b, c, e, 0, 0]), &mut io), Ok(Bstat::COMPLETE));
        io.0[HEADERS as usize..HEADERS as usize + 24].fill(0);
        io.0[PAGES as usize..PAGES as usize + 0x600].fill(0);
        assert_eq!(d.fob(&fob(0xC1, Actuator::READ, 0x8E, [3, b, c, e, 0, 0]), &mut io), Ok(Bstat::COMPLETE));
        assert_eq!(io.0[HEADERS as usize + 16..HEADERS as usize + 24], [16, 17, 18, 19, 20, 21, 22, 23]);
        assert!(io.0[PAGES as usize + 0x400..PAGES as usize + 0x600].iter().all(|x| *x == 0xA3));
        assert!(d.actuators[0].image.blocks.is_empty(), "the other actuator untouched");
        // the CE record, cylinder 750 ID X'134'
        let [b, c, e] = at(750, 0x134);
        assert_eq!([b, c, e], [0x0B, 0xB9, 0x34]);
        assert_eq!(d.fob(&fob(0xC1, Actuator::WRITE, 0x8E, [1, b, c, e, 0, 0]), &mut io), Ok(Bstat::COMPLETE));
        let [b, c, e] = at(751, 12);
        let stop = d.fob(&fob(0xC1, Actuator::READ, 0x8E, [1, b, c, e, 0, 0]), &mut io).unwrap_err();
        assert!(stop.0.contains("not on the actuator"), "{}", stop.0);
        let [b, c, e] = at(3, 766);
        let stop = d.fob(&fob(0xC1, Actuator::READ, 0x8E, [3, b, c, e, 0, 0]), &mut io).unwrap_err();
        assert!(stop.0.contains("not on the actuator"), "{}", stop.0);
    }

    /// A model 2 answers the start-up's Read Sense (tag 8F, bus-out 01 08 08 08) with sense byte
    /// 1's bits 6-7 and sense byte 8's X'40' on, a model 1 with neither; Read Attachment Sense
    /// repeats the last four; a model 2's CE cylinder is 958, and cylinder 959 is off it.
    #[test]
    fn a_model_2_says_so_in_its_sense() {
        let mut d = Nfp { actuators: vec![Actuator::new(0xC0, Model::Two, BlockImage::default()), Actuator::new(0xC1, Model::One, BlockImage::default())], ..Default::default() };
        let mut io = io_with_pages(1, |_| 0);
        let f = |io: &MemIo| io.0[ALES as usize..ALES as usize + 8].to_vec();
        assert_eq!(d.fob(&fob(0xC0, Actuator::SENSE, 0x88, [0, 0x8F, 0x01, 0x08, 0x08, 0x08]), &mut io), Ok(Bstat::COMPLETE));
        assert_eq!(f(&io), [0, 0, 0, 0, 0x03, 0x40, 0x40, 0x40]);
        io.0[ALES as usize..ALES as usize + 8].fill(0xFF);
        assert_eq!(d.fob(&fob(0xC0, Actuator::ATTACHMENT_SENSE, 0x88, [0; 6]), &mut io), Ok(Bstat::COMPLETE));
        assert_eq!(f(&io), [0, 0, 0, 0, 0x03, 0x40, 0x40, 0x40]);
        assert_eq!(d.fob(&fob(0xC1, Actuator::SENSE, 0x88, [0, 0x8F, 0x01, 0x08, 0x08, 0x08]), &mut io), Ok(Bstat::COMPLETE));
        assert_eq!(f(&io), [0; 8]);
        assert_eq!(d.fob(&fob(0xC0, 0x69, 0x80, [0, 0x88, 0, 0, 0, 0]), &mut io), Ok(Bstat::COMPLETE));
        // the sense went where the page list was: a fresh one
        let mut io = io_with_pages(1, |_| 0x5A);
        let [b, c, e] = at(958, 0x134);
        assert_eq!(d.fob(&fob(0xC0, Actuator::WRITE, 0x8E, [1, b, c, e, 0, 0]), &mut io), Ok(Bstat::COMPLETE));
        assert!(d.fob(&fob(0xC1, Actuator::WRITE, 0x8E, [1, b, c, e, 0, 0]), &mut io).unwrap_err().0.contains("not on the actuator"), "a model 1's CE cylinder is 750");
        let [b, c, e] = at(959, 12);
        assert!(d.fob(&fob(0xC0, Actuator::READ, 0x8E, [1, b, c, e, 0, 0]), &mut io).is_err());
        assert_eq!((Actuator::file(Model::One, 0xC0), Actuator::file(Model::Two, 0xC9)), ("3370-C0.img".to_string(), "3370-2-C9.img".to_string()));
    }

    /// As the start-up issues them, the AOB loads the actuator's header register (eight above the
    /// data register plus its position) with x430 and the FOB names x438: the buffer bytes a 29
    /// sends and the status field a Read Sense returns are the register's 8 bytes, not the FOB's.
    #[test]
    fn the_status_field_goes_through_the_header_register() {
        let mut d = Nfp { actuators: vec![Actuator::new(0xC0, Model::Two, BlockImage::default()), Actuator::new(0xC1, Model::Two, BlockImage::default())], ..Default::default() };
        let mut io = MemIo(vec![0u8; 0x1000], HashMap::new());
        let (reg, own) = (0x430usize, 0x438usize);
        io.1.insert(9, reg as u64); // OU C1: position 1
        let at = |c: u8, cmd: u8, cr: [u8; 6]| FobData { address: VirtualAddress::new(own as u64), ..fob(c, cmd, 0x88, cr) };
        io.0[reg..reg + 8].copy_from_slice(&[0xB2, 0, 0xC0, 0, 0xC9, 0, 0, 0]);
        io.0[own..own + 8].fill(0x40);
        assert_eq!(d.fob(&at(0xC1, Actuator::WRITE_BUFFER, [0x08, 0, 0, 0, 0, 0]), &mut io), Ok(Bstat::COMPLETE));
        assert_eq!(d.buffer[&0x08], [0xB2, 0, 0xC0, 0, 0xC9, 0, 0, 0], "the registers at x430, not the blanks at x438");
        io.0[reg..reg + 16].fill(0);
        assert_eq!(d.fob(&at(0xC1, Actuator::SENSE, [0, 0x8F, 0x01, 0x08, 0x08, 0x08]), &mut io), Ok(Bstat::COMPLETE));
        assert_eq!((io.0[reg + 4], io.0[reg + 5]), (0x03, 0x40), "what the start-up tests at x434, x435");
        assert_eq!(io.0[own..own + 8], [0; 8], "the FOB's own address untouched");
    }

    /// Either file of a drive declares both its actuators, of the model the name says; a drive
    /// with files of both models, or at OUs a 9332's or 9335's files hold, is set aside.
    #[test]
    fn the_files_declare_the_drives() {
        let files = ["3370-C1.img", "3370-2-C2.img", "3370-2-C3.img", "3370-C4.img", "3370-2-C5.img", "3370-C8.img", "3370-CB.img"];
        let held = |ou: u8| (ou == 0xC8 || ou == 0xC9).then(|| "9332".to_string());
        let d = declared(|f| files.contains(&f), held);
        assert_eq!(d.len(), 5, "C0, C2, C4, C8, CA: {d:?}");
        assert_eq!(d[0], (0xC0, Ok(Model::One)), "C1's file declares C0 too");
        assert_eq!(d[1], (0xC2, Ok(Model::Two)));
        assert!(matches!(&d[2], (0xC4, Err(e)) if e.contains("model 1 and of a model 2")), "{:?}", d[2]);
        assert!(matches!(&d[3], (0xC8, Err(e)) if e.contains("the 9332 holds them")), "{:?}", d[3]);
        assert_eq!(d[4], (0xCA, Ok(Model::One)));
    }

    /// An image longer than its model's is refused, not read as the shorter disk.
    #[test]
    fn an_image_longer_than_its_model_is_refused() {
        let dir = std::env::temp_dir().join(format!("s38-3370-open-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("3370-C0.img");
        std::fs::File::create(&p).unwrap().set_len(u64::from(Actuator::blocks(Model::Two)) * BlockImage::BLOCK as u64).unwrap();
        let e = Actuator::open(&p, Model::One).unwrap_err();
        assert!(e.to_string().contains("longer than a model 1"), "{e}");
        assert!(Actuator::open(&p, Model::Two).unwrap().blocks.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A drive one of whose files is refused is not attached at all, and its other file is left
    /// as it was; a drive with one file gets the other made.
    #[test]
    fn a_drive_with_a_refused_file_is_refused_whole() {
        let dir = std::env::temp_dir().join(format!("s38-3370-drive-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::File::create(dir.join("3370-C1.img")).unwrap().set_len(u64::from(Actuator::blocks(Model::Two)) * BlockImage::BLOCK as u64).unwrap();
        let e = Actuator::open_drive(&dir, 0xC0, Model::One).unwrap_err().to_string();
        assert!(e.contains("3370-C1.img") && e.contains("longer than a model 1"), "{e}");
        assert!(!dir.join("3370-C0.img").exists(), "the good actuator's file is not made");
        std::fs::File::create(dir.join("3370-C3.img")).unwrap();
        let [a, b] = Actuator::open_drive(&dir, 0xC2, Model::One).unwrap();
        assert_eq!((a.ou, b.ou, a.model, b.model), (0xC2, 0xC3, Model::One, Model::One));
        assert_eq!(std::fs::metadata(dir.join("3370-C2.img")).unwrap().len(), u64::from(Actuator::blocks(Model::One)) * BlockImage::BLOCK as u64);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A drive whose actuator file another run holds is refused `WouldBlock`, by either name of
    /// the file, and opens again once the holder lets go (#444).
    #[test]
    fn a_drive_another_run_holds_is_refused_would_block() {
        let dir = std::env::temp_dir().join(format!("s38-3370-held-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let held = Actuator::open_drive(&dir, 0xC0, Model::One).unwrap();
        let e = Actuator::open_drive(&dir, 0xC0, Model::One).unwrap_err();
        assert_eq!(e.kind(), std::io::ErrorKind::WouldBlock, "{e}");
        assert!(e.to_string().contains("3370-C0.img") && e.to_string().contains("in use"), "{e}");
        drop(held);
        Actuator::open_drive(&dir, 0xC0, Model::One).expect("let go, the drive opens again");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A verify off the actuator stops as a read there does; the data transfers are not kept in
    /// the command list.
    #[test]
    fn a_verify_is_bounded_and_transfers_are_not_listed() {
        let mut d = drive();
        let mut io = io_with_pages(1, |_| 0);
        let [b, c, e] = at(900, 12);
        let stop = d.fob(&fob(0xC0, Actuator::VERIFY, 0x80, [1, b, c, e, 0, 0]), &mut io).unwrap_err();
        assert!(stop.0.contains("verify of 1 blocks from cylinder 900"), "{}", stop.0);
        let [b, c, e] = at(5, 12);
        assert_eq!(d.fob(&fob(0xC0, Actuator::VERIFY, 0x80, [1, b, c, e, 0, 0]), &mut io), Ok(Bstat::COMPLETE));
        assert_eq!(d.fob(&fob(0xC0, Actuator::WRITE, 0x8E, [1, b, c, e, 0, 0]), &mut io), Ok(Bstat::COMPLETE));
        assert_eq!(d.fob(&fob(0xC0, 0x04, 0x80, [0; 6]), &mut io), Ok(Bstat::COMPLETE));
        assert_eq!(d.actuators[0].commands.iter().map(|c| c.0).collect::<Vec<_>>(), [0x04]);
    }

    /// A count of 0 is 256 blocks, so a cylinder's 744 go as 256, 256 and 232.
    #[test]
    fn a_count_of_zero_is_256_blocks() {
        let mut d = drive();
        let mut io = io_with_pages(256, |k| k as u8);
        for (id, n) in [(12, 0u8), (268, 0), (524, 232)] {
            let [b, c, e] = at(2, id);
            assert_eq!(d.fob(&fob(0xC0, Actuator::WRITE, 0x8E, [n, b, c, e, 0, 0]), &mut io), Ok(Bstat::COMPLETE));
        }
        let blocks = &d.actuators[0].image.blocks;
        assert_eq!(blocks.len(), 744);
        assert_eq!((*blocks.keys().next().unwrap(), *blocks.keys().last().unwrap()), (2 * 768 + 12, 2 * 768 + 755));
        assert!(blocks[&(2 * 768 + 12 + 255)][8..].iter().all(|x| *x == 255));
    }

    /// The start-up's control commands: the attachment buffer keeps what Write Buffer Byte
    /// sends, by location, and Read Buffer Byte returns it; sense is zeros (a model 1 actuator,
    /// no condition); the string set-up, CTLI and Reset complete; a command not seen stops, named.
    #[test]
    fn the_start_ups_commands_complete() {
        let mut d = drive();
        let mut io = io_with_pages(1, |_| 0);
        io.0[ALES as usize..ALES as usize + 8].copy_from_slice(&[0x40; 8]);
        assert_eq!(d.fob(&fob(0xC0, 0x0C, 0x80, [0x1B, 0xB0, 0xC8, 0xC9, 0, 0]), &mut io), Ok(Bstat::COMPLETE));
        assert_eq!(d.fob(&fob(0xC0, Actuator::WRITE_BUFFER, 0x88, [0x1D, 0, 0, 0, 0, 0]), &mut io), Ok(Bstat::COMPLETE));
        io.0[ALES as usize..ALES as usize + 8].fill(0xFF);
        assert_eq!(d.fob(&fob(0xC0, Actuator::READ_BUFFER, 0x88, [0x1D, 0, 0, 0, 0, 0]), &mut io), Ok(Bstat::COMPLETE));
        assert_eq!(io.0[ALES as usize..ALES as usize + 8], [0x40; 8]);
        for cr in [[0, 0x53, 0, 0, 0, 0], [0, 0x08, 0xFF, 0, 0, 0]] {
            assert_eq!(d.fob(&fob(0xC0, 0x69, 0x80, cr), &mut io), Ok(Bstat::COMPLETE));
        }
        assert_eq!(d.fob(&fob(0xC0, 0x04, 0x80, [0; 6]), &mut io), Ok(Bstat::COMPLETE));
        io.0[ALES as usize..ALES as usize + 8].fill(0xFF);
        assert_eq!(d.fob(&fob(0xC1, Actuator::SENSE, 0x88, [0, 0x8F, 0x01, 0x08, 0x08, 0x08]), &mut io), Ok(Bstat::COMPLETE));
        assert_eq!(io.0[ALES as usize..ALES as usize + 8], [0; 8]);
        assert_eq!(d.actuators[0].commands.iter().map(|c| c.0).collect::<Vec<_>>(), [0x0C, 0x29, 0x2A, 0x69, 0x69, 0x04]);
        let stop = d.fob(&fob(0xC0, 0x12, 0x88, [0; 6]), &mut io).unwrap_err();
        assert!(stop.0.contains("3370 OU C0 command 12"), "{}", stop.0);
        let stop = d.fob(&fob(0xC2, 0x04, 0x80, [0; 6]), &mut io).unwrap_err();
        assert!(stop.0.contains("no actuator at OU C2"), "{}", stop.0);
    }
}
