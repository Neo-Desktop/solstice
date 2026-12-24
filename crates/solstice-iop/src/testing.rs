//! Fake units and command blocks, for this crate's tests and for anyone else's.
//!
//! These implement the `solstice-devices` TRAITS and nothing else: no image, no
//! ISO, no host file.  A controller test that used a real DASD image would be
//! testing the image.  Nothing in a run constructs these — they exist so the
//! decode can be exercised against sectors whose bytes the test itself chose.

use std::cell::RefCell;
use std::io;
use std::rc::Rc;

use solstice_bus::ioa::{Command, InboundRecord, Ioa, Outcome};
use solstice_bus::ipcf::ServiceSelector;
use solstice_bus::mem::FlatMemory;
use solstice_bus::rrcb::DataIn;
use solstice_bus::sink::{Event, Outbox};
use solstice_bus::wire::{self, VioAddress};
use solstice_bus::{Declared, Iop, SpdBus, Window};
use solstice_devices::traits::{
    DiskGeometry, DiskUnit, OpticalGeometry, OpticalUnit, Sectors, StorageUnit, UnitKind,
};

use crate::control::IopControlIoa;
use crate::storage::StorageIoa;

/// A unit (or a controller) the test keeps a handle on after handing it to the
/// bus, which takes ownership of a `Box<dyn …>`.  A local newtype, because the
/// orphan rule forbids implementing a foreign trait for `Rc<RefCell<_>>`.
pub struct Shared<T>(pub Rc<RefCell<T>>);

impl<T> Shared<T> {
    /// The thing to hand to the bus, and the handle to watch it with.
    pub fn new(inner: T) -> (Shared<T>, Rc<RefCell<T>>) {
        let r = Rc::new(RefCell::new(inner));
        (Shared(r.clone()), r)
    }
}

impl Ioa for Shared<StorageIoa> {
    fn save_state(&self, w: &mut solstice_formats::state::Writer) -> Result<(), solstice_formats::state::StateError> {
        self.0.borrow().save_state(w)
    }
    fn load_state(&mut self, r: &mut solstice_formats::state::Reader) -> Result<(), solstice_formats::state::StateError> {
        self.0.borrow_mut().load_state(r)
    }
    fn name(&self) -> String {
        self.0.borrow().name()
    }
    fn accepts(&self, selector: ServiceSelector) -> bool {
        self.0.borrow().accepts(selector)
    }
    fn command(&mut self, cmd: &Command<'_>, data_in: &mut DataIn<'_>) -> Outcome {
        self.0.borrow_mut().command(cmd, data_in)
    }
    fn tick(&mut self, step: u64) -> Vec<InboundRecord> {
        self.0.borrow_mut().tick(step)
    }
    fn next_deadline(&self) -> Option<u64> {
        self.0.borrow().next_deadline()
    }
    fn connection_opened(&mut self, conn: u32, selector: ServiceSelector, unit: Option<u16>) -> Option<String> {
        self.0.borrow_mut().connection_opened(conn, selector, unit)
    }
    fn connection_closed(&mut self, conn: u32) {
        // Forward EVERY trait method: a wrapper that forwards all but one
        // silently runs the default for that one (a close that reaches the
        // wrapper and never the controller leaves a stale binding).
        self.0.borrow_mut().connection_closed(conn)
    }
}

impl Ioa for Shared<crate::lan::LanIoa> {
    fn save_state(&self, w: &mut solstice_formats::state::Writer) -> Result<(), solstice_formats::state::StateError> {
        self.0.borrow().save_state(w)
    }
    fn load_state(&mut self, r: &mut solstice_formats::state::Reader) -> Result<(), solstice_formats::state::StateError> {
        self.0.borrow_mut().load_state(r)
    }
    // Forward EVERY trait method (see `Shared<StorageIoa>`): `accepts_open` above
    // all, which is how this controller claims its connections.
    fn name(&self) -> String {
        self.0.borrow().name()
    }
    fn accepts(&self, selector: ServiceSelector) -> bool {
        self.0.borrow().accepts(selector)
    }
    fn accepts_open(&self, selector: ServiceSelector, activation: u32) -> bool {
        self.0.borrow().accepts_open(selector, activation)
    }
    fn activation_opened(&mut self, conn: u32, selector: ServiceSelector, activation: u32, step: u64) {
        self.0.borrow_mut().activation_opened(conn, selector, activation, step)
    }
    fn command(&mut self, cmd: &Command<'_>, data_in: &mut DataIn<'_>) -> Outcome {
        self.0.borrow_mut().command(cmd, data_in)
    }
    fn tick(&mut self, step: u64) -> Vec<InboundRecord> {
        self.0.borrow_mut().tick(step)
    }
    fn next_deadline(&self) -> Option<u64> {
        self.0.borrow().next_deadline()
    }
    fn next_poll(&self) -> Option<u64> {
        self.0.borrow().next_poll()
    }
    fn inbound_queued(&mut self, queued: usize) {
        self.0.borrow_mut().inbound_queued(queued)
    }
    fn connection_closed(&mut self, conn: u32) {
        self.0.borrow_mut().connection_closed(conn)
    }
    fn reset(&mut self, step: u64) {
        self.0.borrow_mut().reset(step)
    }
    fn completions(&mut self) -> Vec<solstice_bus::ioa::Completion> {
        self.0.borrow_mut().completions()
    }
    fn inbound_taken(&mut self, taken: &solstice_bus::ioa::Taken<'_>) {
        self.0.borrow_mut().inbound_taken(taken)
    }
    fn drain_notes(&mut self) -> Vec<solstice_bus::ioa::Note> {
        self.0.borrow_mut().drain_notes()
    }
}

impl Ioa for Shared<crate::acme::risc::Lan2617Ioa> {
    fn save_state(&self, w: &mut solstice_formats::state::Writer) -> Result<(), solstice_formats::state::StateError> {
        self.0.borrow().save_state(w)
    }
    fn load_state(&mut self, r: &mut solstice_formats::state::Reader) -> Result<(), solstice_formats::state::StateError> {
        self.0.borrow_mut().load_state(r)
    }
    // Forward EVERY trait method (see `Shared<StorageIoa>`): `card` above all, which is how
    // the bus gives this controller only the opens rung to its own IOP.
    fn name(&self) -> String {
        self.0.borrow().name()
    }
    fn card(&self) -> Option<u8> {
        self.0.borrow().card()
    }
    fn accepts(&self, selector: ServiceSelector) -> bool {
        self.0.borrow().accepts(selector)
    }
    fn accepts_open(&self, selector: ServiceSelector, activation: u32) -> bool {
        self.0.borrow().accepts_open(selector, activation)
    }
    fn activation_opened(&mut self, conn: u32, selector: ServiceSelector, activation: u32, step: u64) {
        self.0.borrow_mut().activation_opened(conn, selector, activation, step)
    }
    fn command(&mut self, cmd: &Command<'_>, data_in: &mut DataIn<'_>) -> Outcome {
        self.0.borrow_mut().command(cmd, data_in)
    }
    fn tick(&mut self, step: u64) -> Vec<InboundRecord> {
        self.0.borrow_mut().tick(step)
    }
    fn next_deadline(&self) -> Option<u64> {
        self.0.borrow().next_deadline()
    }
    fn next_poll(&self) -> Option<u64> {
        self.0.borrow().next_poll()
    }
    fn inbound_queued(&mut self, queued: usize) {
        self.0.borrow_mut().inbound_queued(queued)
    }
    fn connection_opened(&mut self, conn: u32, selector: ServiceSelector, unit: Option<u16>) -> Option<String> {
        self.0.borrow_mut().connection_opened(conn, selector, unit)
    }
    fn connection_closed(&mut self, conn: u32) {
        self.0.borrow_mut().connection_closed(conn)
    }
    fn reset(&mut self, step: u64) {
        self.0.borrow_mut().reset(step)
    }
    fn completions(&mut self) -> Vec<solstice_bus::ioa::Completion> {
        self.0.borrow_mut().completions()
    }
    fn inbound_taken(&mut self, taken: &solstice_bus::ioa::Taken<'_>) {
        self.0.borrow_mut().inbound_taken(taken)
    }
    fn drain_notes(&mut self) -> Vec<solstice_bus::ioa::Note> {
        self.0.borrow_mut().drain_notes()
    }
}

impl Ioa for Shared<IopControlIoa> {
    fn save_state(&self, w: &mut solstice_formats::state::Writer) -> Result<(), solstice_formats::state::StateError> {
        self.0.borrow().save_state(w)
    }
    fn load_state(&mut self, r: &mut solstice_formats::state::Reader) -> Result<(), solstice_formats::state::StateError> {
        self.0.borrow_mut().load_state(r)
    }
    fn name(&self) -> String {
        self.0.borrow().name()
    }
    fn accepts(&self, selector: ServiceSelector) -> bool {
        self.0.borrow().accepts(selector)
    }
    fn accepts_open(&self, selector: ServiceSelector, activation: u32) -> bool {
        self.0.borrow().accepts_open(selector, activation)
    }
    fn command(&mut self, cmd: &Command<'_>, data_in: &mut DataIn<'_>) -> Outcome {
        self.0.borrow_mut().command(cmd, data_in)
    }
    fn tick(&mut self, step: u64) -> Vec<InboundRecord> {
        self.0.borrow_mut().tick(step)
    }
    fn next_deadline(&self) -> Option<u64> {
        self.0.borrow().next_deadline()
    }
    fn connection_opened(&mut self, conn: u32, selector: ServiceSelector, unit: Option<u16>) -> Option<String> {
        self.0.borrow_mut().connection_opened(conn, selector, unit)
    }
    fn connection_closed(&mut self, conn: u32) {
        self.0.borrow_mut().connection_closed(conn)
    }
    fn reset(&mut self, step: u64) {
        self.0.borrow_mut().reset(step)
    }
    fn completions(&mut self) -> Vec<solstice_bus::ioa::Completion> {
        // The Activates held for a LAN port's GetConfig are answered here.
        self.0.borrow_mut().completions()
    }
    fn drain_notes(&mut self) -> Vec<solstice_bus::ioa::Note> {
        self.0.borrow_mut().drain_notes()
    }
}

impl StorageUnit for Shared<FakeDisk> {
    fn kind(&self) -> UnitKind {
        self.0.borrow().kind()
    }
    fn status(&self) -> [u8; 4] {
        self.0.borrow().status()
    }
    fn describe(&self) -> String {
        self.0.borrow().describe()
    }
}

impl DiskUnit for Shared<FakeDisk> {
    fn geometry(&self) -> DiskGeometry {
        self.0.borrow().geometry()
    }
    fn read(&mut self, start: u64, count: usize) -> io::Result<Sectors> {
        self.0.borrow_mut().read(start, count)
    }
    fn write(&mut self, start: u64, sectors: &Sectors) -> io::Result<()> {
        self.0.borrow_mut().write(start, sectors)
    }
    fn write_pattern(&mut self, start: u64, count: usize, byte: u8) -> io::Result<()> {
        self.0.borrow_mut().write_pattern(start, count, byte)
    }
}

impl StorageUnit for Shared<FakeOptical> {
    fn kind(&self) -> UnitKind {
        self.0.borrow().kind()
    }
    fn status(&self) -> [u8; 4] {
        self.0.borrow().status()
    }
    fn describe(&self) -> String {
        self.0.borrow().describe()
    }
}

impl OpticalUnit for Shared<FakeOptical> {
    fn geometry(&self) -> OpticalGeometry {
        self.0.borrow().geometry()
    }
    fn read(&mut self, lba: u64, count: usize) -> io::Result<Vec<u8>> {
        self.0.borrow_mut().read(lba, count)
    }
    fn mount(&mut self, path: Option<&std::path::Path>) -> io::Result<()> {
        self.0.borrow_mut().mount(path)
    }
    fn medium(&self) -> Option<std::path::PathBuf> {
        self.0.borrow().medium()
    }
}

/// A 6607-shaped disk over a byte vector: 520-byte sectors, the 8-byte header
/// FIRST (the DASD image convention).
pub struct FakeDisk {
    pub geometry: DiskGeometry,
    pub bytes: Vec<u8>,
    /// What `0x0200` Report Status answers: byte1 `0x80` = operational, the one
    /// bit both consumers agree on.
    pub status: [u8; 4],
    /// Every `write` the controller made, as `(start, sector count)`.
    pub writes: Vec<(u64, usize)>,
    /// Every `write_pattern`, as `(start, count, byte)`.
    pub patterns: Vec<(u64, usize, u8)>,
}

impl FakeDisk {
    pub fn new(sectors: u64) -> FakeDisk {
        let geometry = DiskGeometry { sectors, sector_size: 520, header_bytes: 8 };
        FakeDisk {
            geometry,
            bytes: vec![0; (sectors as usize) * 520],
            status: [0x00, 0x80, 0x00, 0x00],
            writes: Vec::new(),
            patterns: Vec::new(),
        }
    }

    /// Put known bytes in one sector: the header, then the start of the data.
    pub fn place(&mut self, sector: u64, header: [u8; 8], data_prefix: &[u8]) {
        let at = sector as usize * self.geometry.sector_size;
        self.bytes[at..at + 8].copy_from_slice(&header);
        self.bytes[at + 8..at + 8 + data_prefix.len()].copy_from_slice(data_prefix);
    }

    pub fn sector(&self, sector: u64) -> &[u8] {
        let at = sector as usize * self.geometry.sector_size;
        &self.bytes[at..at + self.geometry.sector_size]
    }
}

impl StorageUnit for FakeDisk {
    fn kind(&self) -> UnitKind {
        UnitKind::Disk
    }
    fn status(&self) -> [u8; 4] {
        self.status
    }
    fn describe(&self) -> String {
        format!("fake disk, {} sectors", self.geometry.sectors)
    }
}

impl DiskUnit for FakeDisk {
    fn geometry(&self) -> DiskGeometry {
        self.geometry
    }

    fn read(&mut self, start: u64, count: usize) -> io::Result<Sectors> {
        let g = self.geometry;
        if start + count as u64 > g.sectors {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "past the end of the unit"));
        }
        let mut s = Sectors::default();
        for i in 0..count {
            let at = (start as usize + i) * g.sector_size;
            s.headers.extend_from_slice(&self.bytes[at..at + g.header_bytes]);
            s.data.extend_from_slice(&self.bytes[at + g.header_bytes..at + g.sector_size]);
        }
        Ok(s)
    }

    fn write(&mut self, start: u64, sectors: &Sectors) -> io::Result<()> {
        let g = self.geometry;
        let count = sectors.headers.len() / g.header_bytes;
        for i in 0..count {
            let at = (start as usize + i) * g.sector_size;
            if at + g.sector_size > self.bytes.len() {
                return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "past the end of the unit"));
            }
            self.bytes[at..at + g.header_bytes]
                .copy_from_slice(&sectors.headers[i * g.header_bytes..(i + 1) * g.header_bytes]);
            self.bytes[at + g.header_bytes..at + g.sector_size]
                .copy_from_slice(&sectors.data[i * g.data_bytes()..(i + 1) * g.data_bytes()]);
        }
        self.writes.push((start, count));
        Ok(())
    }

    fn write_pattern(&mut self, start: u64, count: usize, byte: u8) -> io::Result<()> {
        let g = self.geometry;
        let at = start as usize * g.sector_size;
        let end = (at + count * g.sector_size).min(self.bytes.len());
        self.bytes[at..end].fill(byte);
        self.patterns.push((start, count, byte));
        Ok(())
    }
}

/// A 6320-shaped optical drive over a byte vector.
pub struct FakeOptical {
    pub geometry: OpticalGeometry,
    pub bytes: Vec<u8>,
    /// `0x0200`'s four bytes: byte0 bit `0x01` = media in the device.
    pub status: [u8; 4],
    pub mounts: Vec<Option<String>>,
    /// The disc in the drive, by path: a new fake holds `fake.iso`.
    pub medium: Option<std::path::PathBuf>,
}

impl FakeOptical {
    pub fn new(blocks: u64) -> FakeOptical {
        FakeOptical {
            geometry: OpticalGeometry { blocks, block_size: 2048, media_present: true },
            bytes: vec![0; (blocks as usize) * 2048],
            status: [0x01, 0x00, 0x00, 0x00],
            mounts: Vec::new(),
            medium: Some(std::path::PathBuf::from("fake.iso")),
        }
    }

    pub fn place(&mut self, lba: u64, bytes: &[u8]) {
        let at = lba as usize * self.geometry.block_size;
        self.bytes[at..at + bytes.len()].copy_from_slice(bytes);
    }
}

impl StorageUnit for FakeOptical {
    fn kind(&self) -> UnitKind {
        UnitKind::Optical
    }
    fn status(&self) -> [u8; 4] {
        self.status
    }
    fn describe(&self) -> String {
        format!("fake optical, {} blocks", self.geometry.blocks)
    }
}

impl OpticalUnit for FakeOptical {
    fn geometry(&self) -> OpticalGeometry {
        self.geometry
    }

    fn read(&mut self, lba: u64, count: usize) -> io::Result<Vec<u8>> {
        let bs = self.geometry.block_size;
        let at = lba as usize * bs;
        let mut out = vec![0u8; count * bs];
        let have = self.bytes.len().saturating_sub(at).min(out.len());
        if have > 0 {
            out[..have].copy_from_slice(&self.bytes[at..at + have]);
        }
        Ok(out)
    }

    fn mount(&mut self, path: Option<&std::path::Path>) -> io::Result<()> {
        self.mounts.push(path.map(|p| p.display().to_string()));
        self.geometry.media_present = path.is_some();
        self.medium = path.map(|p| p.to_path_buf());
        Ok(())
    }

    fn medium(&self) -> Option<std::path::PathBuf> {
        self.medium.clone()
    }
}

/// A hex string, whitespace ignored — the way the documents print a block.
pub fn block_of(hex: &str) -> Vec<u8> {
    let s: String = hex.chars().filter(|c| !c.is_whitespace()).collect();
    assert_eq!(s.len() % 2, 0, "a block is whole bytes: {hex:?}");
    (0..s.len() / 2)
        .map(|i| u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).expect("hex"))
        .collect()
}

/// A [`Command`] with no bus behind it, for decode tests.  Anything that needs
/// a [`solstice_bus::rrcb::DataIn`] has to go through the bus itself: the sink
/// cannot be constructed outside `solstice-bus`.
pub fn fake_command<'a>(
    code: u16,
    block: &'a [u8],
    data_out: &'a [u8],
    selector: ServiceSelector,
) -> Command<'a> {
    Command { code, block, data_out, conn: 2, selector, activation: 0, request_id: 0x1a000, step: 1_000 }
}

// =========================================================== the bus harness
//
// A controller answers into a `DataIn`, and that sink cannot be constructed
// outside `solstice-bus` (its `new` is `pub(crate)`) — the same design that
// stops a controller naming a guest address.  So a controller test drives the
// REAL bus: it programs a TCE window, builds an RRCB, rings the doorbell, and
// reads the answer back out of guest memory at the address the TCE resolved,
// which is what the guest itself would read.

// ------------------------------------------------------------- the addresses
// Every one of these is a TOKEN and the frame its TCE entry resolves to; the
// test names them, the controller never can.

pub const TABLE: u64 = 0x0010_0000;
pub const RING: u64 = 0x0002_0000;
pub const RRCB_TOKEN: u32 = 0x000a_0000;
pub const RRCB_REAL: u64 = 0x0020_0000;
/// The DATA-IN buffers, one per `0x4800` descriptor.  Each is [`IN_PAGES`] I/O pages mapped
/// to consecutive frames, so a buffer of up to `IN_PAGES` x 4 KB is contiguous in real storage
/// as well as in I/O space (the bus moves each I/O page through its own entry).
pub const IN: [(u32, u64); 3] = [
    (0x000a_1000, 0x0030_0000),
    (0x000b_1000, 0x0031_0000),
    (0x000c_1000, 0x0032_0000),
];
/// The I/O pages each [`IN`] buffer is mapped for.
pub const IN_PAGES: u32 = 16;

/// A TCE entry that resolves to `frame`: `real = ((entry[1..7] >> 4) << 12) |
/// token & 0xfff`, valid bit `entry[6] & 0x08` (`iommu.rs`).
pub fn tce(frame: u64) -> [u8; 8] {
    let v48 = ((frame >> 12) << 4) | 0x8;
    let b = v48.to_be_bytes();
    [0, b[2], b[3], b[4], b[5], b[6], b[7], 0]
}

pub fn index_of(token: u32) -> u32 {
    (token >> 12) & 0x7_ffff
}

// ------------------------------------------------------------- the harness

pub struct Bench {
    pub bus: SpdBus,
    pub mem: FlatMemory,
    pub sink: Outbox,
    id: u32,
    /// The guest step of the last exchange.
    pub step: u64,
    /// Answers the harness gives, in order, to records that ask for one (their buffer header
    /// names an exchange): `(extended status, reply data)`.  A record that asks with none
    /// queued is taken with a plain response.
    pub answers: std::collections::VecDeque<([u8; 16], Vec<u8>)>,
}

pub struct Answer {
    pub status: Option<u32>,
    /// The whole op-end record that carried `status`, as the bus composed it.
    pub record: Option<Vec<u8>>,
    pub halt: Option<String>,
    pub declines: Vec<String>,
}

impl Answer {
    pub fn completed(&self) -> u32 {
        assert!(self.halt.is_none(), "halted: {:?}", self.halt);
        assert!(self.declines.is_empty(), "declined: {:?}", self.declines);
        self.status.expect("no op-end was posted")
    }
    pub fn halted(&self) -> &str {
        self.halt.as_deref().unwrap_or_else(|| panic!("no halt; status {:?}", self.status))
    }
    pub fn declined(&self) -> &str {
        assert!(self.halt.is_none(), "halted: {:?}", self.halt);
        self.declines.first().map(|s| s.as_str()).expect("no decline")
    }
}

impl Bench {
    pub fn new(ioa: Box<dyn Ioa>) -> Bench {
        let mut iop = Iop::new(1, solstice_bus::BusUnit::new(1).unwrap(), Declared::new(0xF6F7F5F6, "declared — the 6756 CFIOP"));
        iop.ioas.push(ioa);
        let mut sink = Outbox::new();
        iop.register_write(wire::reg::STACK_BASE, RING, &mut sink);
        iop.iommu.program(0, Window { table: TABLE, start: 0, size: 1 });
        // The bench's guest answers no storage request: the unit takes pages of its window.
        iop.storage = solstice_bus::bus::Storage::Scanning;
        let mut b = Bench {
            bus: SpdBus::new(1).with_unit(iop),
            mem: FlatMemory::new(),
            sink,
            id: 0x0001_a000,
            step: 1_000_000,
            answers: std::collections::VecDeque::new(),
        };
        b.mem.place(TABLE + index_of(RRCB_TOKEN) as u64 * 8, &tce(RRCB_REAL));
        for (token, real) in IN {
            for k in 0..IN_PAGES {
                b.mem.place(TABLE + (index_of(token) + k) as u64 * 8, &tce(real + k as u64 * 0x1000));
            }
        }
        b
    }

    /// One exchange: build the RRCB, ring the doorbell, post what is due.
    /// Ring with DATA-OUT that rides out of line: `data_out` is
    /// `(token, bytes)` and each is placed at that token's real address.
    pub fn ring_ool(&mut self, conn: u32, block: &[u8], data_out: &[(u32, Vec<u8>)]) -> Answer {
        for i in 0..64u64 {
            self.mem.place(RING + i * 0x40, &[solstice_bus::ring::FREE]);
        }
        let mut descs = Vec::new();
        for (token, bytes) in data_out {
            let real = IN.iter().find(|(t, _)| t == token).expect("a known token").1;
            self.mem.place(real, bytes);
            descs.push((*token, bytes.len() as u16));
        }
        self.id += 1;
        self.step += 10_000;
        let rrcb = build_rrcb_ool(conn, self.id, block, &descs, &[]);
        self.mem.place(RRCB_REAL, &rrcb);
        let mut wire12 = [0u8; 12];
        wire12[1..3].copy_from_slice(&(rrcb.len() as u16).to_be_bytes());
        wire12[3] = 0x01;
        wire12[4..8].copy_from_slice(&RRCB_TOKEN.to_be_bytes());
        wire12[8..12].copy_from_slice(&conn.to_be_bytes());
        let ea = solstice_bus::wire::VioAddress::compose(1, solstice_bus::wire::reg::DOORBELL);
        let w0 = u64::from_be_bytes([0, 0, 0, 0, wire12[0], wire12[1], wire12[2], wire12[3]]);
        let w1 = u64::from_be_bytes([
            wire12[4], wire12[5], wire12[6], wire12[7], wire12[8], wire12[9], wire12[10], wire12[11],
        ]);
        self.bus.store(ea, w0, self.step, &mut self.mem, &mut self.sink);
        self.bus.store(ea + 8, w1, self.step, &mut self.mem, &mut self.sink);
        self.settle(self.step + 100_000)
    }

    pub fn ring(
        &mut self,
        conn: u32,
        block: &[u8],
        data_out: &[u8],
        data_in: &[(u32, u16)],
    ) -> Answer {
        self.doorbell(conn, block, data_out, data_in);
        self.settle(self.step + 100_000)
    }

    /// [`Self::ring`]'s doorbell alone, at the next step: the controller has taken the
    /// command and no deadline has been ticked since.  Returns the step it rang at.
    pub fn doorbell(&mut self, conn: u32, block: &[u8], data_out: &[u8], data_in: &[(u32, u16)]) -> u64 {
        for i in 0..64u64 {
            self.mem.place(RING + i * 0x40, &[solstice_bus::ring::FREE]);
        }
        for (token, real) in IN {
            if data_in.iter().any(|(t, _)| *t == token) {
                self.mem.place(real, &vec![0u8; 0x2000]);
            }
        }
        self.id += 1;
        self.step += 10_000;
        let rrcb = build_rrcb(conn, self.id, block, data_out, data_in);
        self.mem.place(RRCB_REAL, &rrcb);

        let mut wire12 = [0u8; 12];
        wire12[1..3].copy_from_slice(&(rrcb.len() as u16).to_be_bytes());
        wire12[3] = 0x01; // form: this message carries a token
        wire12[4..8].copy_from_slice(&RRCB_TOKEN.to_be_bytes());
        wire12[8..12].copy_from_slice(&conn.to_be_bytes());
        let word0 = u64::from_be_bytes([0, 0, 0, 0, wire12[0], wire12[1], wire12[2], wire12[3]]);
        let word1 = u64::from_be_bytes([
            wire12[4], wire12[5], wire12[6], wire12[7], wire12[8], wire12[9], wire12[10], wire12[11],
        ]);

        self.sink.drain();
        let ea = VioAddress::compose(1, wire::reg::DOORBELL);
        self.bus.store(ea, word0, self.step, &mut self.mem, &mut self.sink);
        self.bus.store(ea + 8, word1, self.step, &mut self.mem, &mut self.sink);
        self.step
    }

    /// Let the clock run to `step` and report what the bus posted up to then.
    pub fn settle(&mut self, step: u64) -> Answer {
        // A LIVE unit posts one record per tick and asks to be ticked again
        // at the next step (`SpdBus::tick`: one record per external
        // interrupt); the host frees each slot before the next lands.  Tick
        // until the bus stops asking for the very next step.
        let mut at = step;
        loop {
            for i in 0..64u64 {
                self.mem.place(RING + i * 0x40, &[solstice_bus::ring::FREE]);
            }
            self.bus.tick(at, &mut self.mem, &mut self.sink);
            match self.bus.next_deadline() {
                Some(d) if d == at + 1 => at = d,
                _ => break,
            }
        }
        // Consume whatever device-originated records that tick posted, the way
        // the guest does: its IPCF response is the form-0x02 doorbell, and that
        // is ALSO the signal that frees the page the record named.  A harness
        // that never sent it would model a host that never consumes, and the
        // IOMMU window would exhaust after a handful of records.
        let posted: Vec<Vec<u8>> = self
            .sink
            .events
            .iter()
            .filter_map(|e| match e {
                Event::Posted { kind, record, .. } if *kind == "inbound" => Some(record.clone()),
                _ => None,
            })
            .collect();
        for rec in posted {
            self.respond_to_record(step, &rec);
        }
        Answer {
            status: self.sink.events.iter().rev().find_map(|e| match e {
                Event::Posted { kind, status, .. } if *kind != "suopc" => Some(*status),
                _ => None,
            }),
            record: self.sink.events.iter().rev().find_map(|e| match e {
                Event::Posted { kind, record, .. } if *kind != "suopc" => Some(record.clone()),
                _ => None,
            }),
            halt: self.sink.halted().map(|h| format!("{h:?}")),
            declines: self.sink.declines().map(|d| d.reason.clone()).collect(),
        }
    }

    /// The guest's IPCF response to an inbound record: the form-`0x02` doorbell.
    /// Nothing is owed back, and the page the record named is free again.
    /// The guest's response to one posted record: for a record whose buffer header names an
    /// exchange (a request the system answers), the next queued answer is stored where the
    /// header's `+0x14` and the buffer's closing reply-area descriptor point, and the
    /// response names the exchange with the extended-status flag; otherwise a plain one.
    pub fn respond_to_record(&mut self, step: u64, rec: &[u8]) {
        let token = u32::from_be_bytes([rec[0x10], rec[0x11], rec[0x12], rec[0x13]]);
        let mlen = u16::from_be_bytes([rec[0x0d], rec[0x0e]]) as usize;
        let resolve = |b: &mut Bench, t: u32| b.bus.units[0].iommu.resolve(&mut b.mem, 0, t, None).ok();
        let Some(page) = resolve(self, token).filter(|_| token != 0 && mlen >= 0x18) else {
            return self.respond_to_inbound(step);
        };
        use solstice_bus::mem::GuestMemory;
        let buf = self.mem.read_vec(page, mlen).unwrap_or_default();
        let id = u32::from_be_bytes([buf[0x0c], buf[0x0d], buf[0x0e], buf[0x0f]]);
        let mut flags = 0u64;
        if id != 0 {
            if let Some((ext, data)) = self.answers.pop_front() {
                let ext_at = u32::from_be_bytes([buf[0x14], buf[0x15], buf[0x16], buf[0x17]]);
                let reply_at = u32::from_be_bytes([buf[mlen - 4], buf[mlen - 3], buf[mlen - 2], buf[mlen - 1]]);
                if let Some(r) = resolve(self, ext_at) {
                    let _ = self.mem.write(r, &ext);
                }
                if let Some(r) = resolve(self, reply_at) {
                    let _ = self.mem.write(r, &data);
                }
                flags = 0x80;
            }
        }
        let ea = solstice_bus::wire::VioAddress::compose(1, solstice_bus::wire::reg::DOORBELL);
        self.bus.store(ea, 0x02 | flags << 8, step, &mut self.mem, &mut self.sink);
        self.bus.store(ea + 8, (id as u64) << 32, step, &mut self.mem, &mut self.sink);
    }

    pub fn respond_to_inbound(&mut self, step: u64) {
        let ea = solstice_bus::wire::VioAddress::compose(1, solstice_bus::wire::reg::DOORBELL);
        let w0 = u64::from_be_bytes([0, 0, 0, 0, 0x00, 0x00, 0x00, 0x02]);
        self.bus.store(ea, w0, step, &mut self.mem, &mut self.sink);
        self.bus.store(ea + 8, 0, step, &mut self.mem, &mut self.sink);
    }

    /// Open one IPCF connection that names no unit and return the id the IOP assigned.  The
    /// IOP's own control connection names the IOP (`0xffffffff`), as the system's open does.
    pub fn open(&mut self, selector: ServiceSelector, local: u32) -> u32 {
        let to = if selector == ServiceSelector::IOP_CONTROL { u32::MAX } else { 0 };
        self.open_to(selector, to, local)
    }

    /// Open one IPCF connection naming `unit` at the block's `+0x0e` (the unit's
    /// RST key, high half; 0 = none) and return the id the IOP assigned.  The
    /// field is the one an activation fills (`open_block::UNIT`, `ACTIVATION`).
    pub fn open_unit(&mut self, selector: ServiceSelector, local: u32, unit: u16) -> u32 {
        self.open_to(selector, (unit as u32) << 16, local)
    }

    /// Open one IPCF connection to an activation (`open_block::ACTIVATION`).
    pub fn open_to(&mut self, selector: ServiceSelector, activation: u32, local: u32) -> u32 {
        let mut blk = vec![0u8; 0x28];
        blk[0x0c..0x0e].copy_from_slice(&0x0004u16.to_be_bytes());
        blk[0x0e..0x12].copy_from_slice(&activation.to_be_bytes());
        blk[0x00..0x02].copy_from_slice(&0x0028u16.to_be_bytes());
        blk[0x02..0x04].copy_from_slice(&0x0100u16.to_be_bytes());
        blk[0x04..0x08].copy_from_slice(&local.to_be_bytes());
        blk[0x08..0x0a].copy_from_slice(&selector.service.to_be_bytes());
        blk[0x0a..0x0c].copy_from_slice(&selector.qualifier.to_be_bytes());
        self.ring(0xffff_ffff, &blk, &[], &[]);
        self.bus.units[0]
            .conns
            .by_local(local)
            .unwrap_or_else(|| panic!("the open of {selector:?} opened no connection"))
            .id
    }

    /// Close one IPCF connection with a `CLOSE_COMPLETE` (`0x2200`), the retire
    /// path: the bus calls the owning controller's [`Ioa::connection_closed`]
    /// and drops the connection.  The target is named in the block's
    /// `0x04..0x08` (bus.rs), as the guest names it on the wire.
    pub fn close(&mut self, conn: u32) {
        let mut blk = vec![0u8; 0x28];
        blk[0x00..0x02].copy_from_slice(&0x0028u16.to_be_bytes());
        blk[0x02..0x04].copy_from_slice(&solstice_bus::ipcf::CLOSE_COMPLETE.to_be_bytes());
        blk[0x04..0x08].copy_from_slice(&conn.to_be_bytes());
        self.ring(0xffff_ffff, &blk, &[], &[]);
    }

    pub fn snapshot(&mut self, which: usize, len: usize) -> Vec<u8> {
        self.mem.snapshot(IN[which].1, len)
    }
}

/// An RRCB: the `0x18` header, one in-line `0x3000` REQUEST, an optional
/// in-line `0x7000` DATA-OUT, then one `0x4800` out-of-line descriptor per
/// DATA-IN buffer.
/// The same, with DATA-OUT that rides OUT OF LINE (`0x6800`) instead of in the
/// RRCB.  That is how every write of a page or more arrives — an RRCB is capped
/// at `0x1000`, so 4160 bytes cannot ride in line.
pub fn build_rrcb_ool(conn: u32, id: u32, block: &[u8], data_out: &[(u32, u16)], data_in: &[(u32, u16)]) -> Vec<u8> {
    let mut b = vec![0u8; 0x18];
    b[0x04..0x08].copy_from_slice(&conn.to_be_bytes());
    b[0x0c..0x10].copy_from_slice(&id.to_be_bytes());
    let at = b.len();
    b.extend_from_slice(&0x3000u16.to_be_bytes());
    b.extend_from_slice(&(block.len() as u16).to_be_bytes());
    b.extend_from_slice(block);
    b.resize(at + ((block.len() + 0xb) & !7), 0);
    for (token, len) in data_out {
        b.extend_from_slice(&0x6800u16.to_be_bytes());
        b.extend_from_slice(&len.to_be_bytes());
        b.extend_from_slice(&token.to_be_bytes());
    }
    for (token, len) in data_in {
        b.extend_from_slice(&0x4800u16.to_be_bytes());
        b.extend_from_slice(&len.to_be_bytes());
        b.extend_from_slice(&token.to_be_bytes());
    }
    let len = b.len() as u32;
    b[0x00..0x04].copy_from_slice(&len.to_be_bytes());
    b
}

pub fn build_rrcb(conn: u32, id: u32, block: &[u8], data_out: &[u8], data_in: &[(u32, u16)]) -> Vec<u8> {
    let mut b = vec![0u8; 0x18];
    b[0x04..0x08].copy_from_slice(&conn.to_be_bytes());
    b[0x0c..0x10].copy_from_slice(&id.to_be_bytes());
    let inline = |b: &mut Vec<u8>, kind: u16, body: &[u8]| {
        let at = b.len();
        b.extend_from_slice(&kind.to_be_bytes());
        b.extend_from_slice(&(body.len() as u16).to_be_bytes());
        b.extend_from_slice(body);
        // The walk's advance for an in-line descriptor: (len + 0xb) & !7.
        b.resize(at + ((body.len() + 0xb) & !7), 0);
    };
    inline(&mut b, 0x3000, block);
    if !data_out.is_empty() {
        inline(&mut b, 0x7000, data_out);
    }
    for (token, len) in data_in {
        b.extend_from_slice(&0x4800u16.to_be_bytes());
        b.extend_from_slice(&len.to_be_bytes());
        b.extend_from_slice(&token.to_be_bytes());
    }
    let len = b.len() as u32;
    b[0x00..0x04].copy_from_slice(&len.to_be_bytes());
    b
}

/// `000c <cmd> <a> <b>` — the twelve-byte block most storage commands use.
pub fn block12(cmd: u16, a: u32, c: u32) -> Vec<u8> {
    let mut b = vec![0u8; 12];
    b[0x00..0x02].copy_from_slice(&0x000cu16.to_be_bytes());
    b[0x02..0x04].copy_from_slice(&cmd.to_be_bytes());
    b[0x04..0x08].copy_from_slice(&a.to_be_bytes());
    b[0x08..0x0c].copy_from_slice(&c.to_be_bytes());
    b
}
