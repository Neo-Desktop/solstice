//! The bus under the system: `solstice-bus` with the machine's controllers attached.
//!
//! **`CpuMemory`** is the bus's view of guest storage — the bus's DMA lands in the guest's
//! RAM through the processor's `foreign_wrote` (`solstice_processor::Processor`), so the
//! translation cache and the tag store see it as any host write.  It names the write's source
//! as DMA, which is what labels the tag loss
//! (in the architecture an I/O device storing into storage clears the tags of the blocks it
//! touches, so the loss is architected).  It does NOT touch the page table's R/C bits — the
//! architecture's Change bit follows a **Store instruction**, and a TCE-mapped DMA is not one.

use solstice_bus::ioa::LastResortIoa;
use solstice_bus::mem::{GuestMemory, MemError, Real};
use solstice_bus::sink::Outbox;
use solstice_bus::{BusUnit, CardIop, CeAck, CeAnswer, CeMessageBytes, Declared, Iop, ServiceProcessorUnit, SpAddress, SpTakes, SpdBus};
use solstice_devices::{DasdUnit, Display5250, UnitKind};
use std::path::{Path, PathBuf};
use solstice_iop::declarations::{Resource, Topology};
use solstice_iop::workstation::{InputOutcome, WorkstationIoa};
use solstice_iop::storage::GuestMedia;
use solstice_iop::{IopControlIoa, StorageIoa};
use solstice_processor::{loss, Processor, RealStore};

/// The tag-loss cause a device write is counted under.
const HOST_SOURCE_DMA: u8 = loss::DMA;

/// Guest storage as the bus sees it, over any processor.
pub struct CpuMemory<'a, P: Processor> {
    pub cpu: &'a mut P,
}

impl<P: Processor> GuestMemory for CpuMemory<'_, P> {
    fn read(&mut self, at: Real, into: &mut [u8]) -> Result<(), MemError> {
        self.cpu.store().read(at.get(), into).map_err(|_| MemError {
            real: at.get(),
            len: into.len(),
            what: "unmapped",
        })
    }
    /// A no-op: nothing records the purpose of a DMA write.  The bus's `note` call sites
    /// are where the write's purpose is known, for a consumer that wants it.
    fn note(&mut self, _kind: &'static str) {}
    fn write(&mut self, at: Real, from: &[u8]) -> Result<(), MemError> {
        self.cpu.foreign_wrote(at.get(), from.len() as u64, HOST_SOURCE_DMA);
        self.cpu.store_mut().write(at.get(), from).map_err(|_| MemError {
            real: at.get(),
            len: from.len(),
            what: "unmapped",
        })
    }
}

/// What the storage controller has served, for the front panel's activity meters: the
/// optical drive's bytes and operations, the DASD's, and the sectors written to the DASD.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StorageActivity {
    pub optical_bytes: u64,
    pub optical_ops: u64,
    pub dasd_bytes: u64,
    pub dasd_ops: u64,
    pub sectors_written: u64,
}

/// The front panel's one sample of the bus: the storage totals, the IOP's counters, the
/// IPCF connections open, the tape unit's bytes and operations.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BusSample {
    pub optical_bytes: u64,
    pub optical_ops: u64,
    pub dasd_bytes: u64,
    pub dasd_ops: u64,
    pub sectors_written: u64,
    pub doorbells: u64,
    pub answered: u64,
    pub posted: u64,
    pub declined: u64,
    pub suopc: u64,
    pub inbound: u64,
    pub taken: u64,
    pub connections: u64,
    pub tape_bytes: u64,
    pub tape_ops: u64,
}

/// Why the storage controller did not attach: what the trace says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StorageRefusal {
    pub message: String,
}

impl StorageRefusal {
    fn of(message: String) -> StorageRefusal {
        StorageRefusal { message }
    }
}

/// A disk unit as the storage controller attaches it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiskAttach {
    /// The unit's address on the controller: the high halfword of its RST key (0x01NN for
    /// unit NN).
    pub address: u16,
    /// The DASD image file the unit is; `None` is a unit in memory.
    pub image: Option<PathBuf>,
    /// The unit's "CCIN-model", such as 6717-050.
    pub model: String,
    /// The unit's size, in sectors.
    pub sectors: u64,
    /// The image is recreated when it is opened.
    pub fresh: bool,
}

/// A resource as the IOP declares it: one entry of its Resource Scan Table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeclaredResource {
    /// The resource key, the entry's first word.
    pub key: u32,
    /// The CCIN, 4 characters (`"6607"`, `"266C"`).
    pub ccin: String,
    /// The model, 3 characters; empty leaves the field zero.
    pub model: String,
    /// The serial number; empty leaves the field zero.
    pub serial: String,
    /// The resource is operational.
    pub operational: bool,
    /// The resource is the load source.
    pub load_source: bool,
    /// The format of its unit address, as the entry carries it (0 for a storage unit).
    pub unit_address_format: u8,
    /// The unit address is 32 bits.
    pub wide: bool,
}

pub struct BusBridge {
    pub bus: SpdBus,
    pub sink: Outbox,
    /// A handle on the workstation controller, so a keystroke from the console
    /// transport can reach its display.
    workstation: Option<std::rc::Rc<std::cell::RefCell<WorkstationIoa>>>,
    /// A handle on the storage controller, so the front panel can read what it
    /// has served.
    storage: Option<std::rc::Rc<std::cell::RefCell<StorageIoa>>>,
    control: Option<std::rc::Rc<std::cell::RefCell<IopControlIoa>>>,
    /// The Ethernet port, once attached.
    lan: Option<std::rc::Rc<std::cell::RefCell<solstice_iop::lan::LanIoa>>>,
    /// The 2617 LAN IOP, an IOP of its own on the bus, once attached.
    lan_iop: Option<std::rc::Rc<std::cell::RefCell<solstice_iop::acme::risc::Lan2617Ioa>>>,
    /// The `0x0332` Resource Scan Table payload, as `Topology::rst_reply` composes it from
    /// the declared units, kept so the run can LOG THE WIRE BYTES it declared: the banner
    /// prints the declaration, this is the bytes that declaration becomes.  Empty until the
    /// controllers attach.
    rst_record: Vec<u8>,
}

impl BusBridge {
    /// Attach the Ethernet port's controller: it claims the connections the system
    /// opens to the port's task layers, which the IOP control connection activates --
    /// so it needs the control controller attached first.
    ///
    /// `rate` is the bus's clock in ticks a second -- the machine's declared `clock.rate` --
    /// which the port's times scale to.
    pub fn attach_lan(
        &mut self,
        wire: Option<Box<dyn solstice_devices::EthernetPort>>,
        mac: [u8; 6],
        rate: u64,
        port_key: u32,
    ) -> Result<(), String> {
        let Some(control) = &self.control else {
            return Err("the LAN port needs the IOP control connection attached first".into());
        };
        // The port's MAC program fetches the line's configuration while its Activate is
        // unanswered (GetConfig, `lan::config`): the control connection holds that Activate.
        control.borrow_mut().hold_for_config(true);
        let mut lan = solstice_iop::lan::LanIoa::new(control.borrow().activations())
            .with_control_requests(control.borrow().up_requests())
            .with_mac(mac)
            .with_clock_rate(rate)
            .with_unit_address(port_key);
        if let Some(w) = wire {
            lan = lan.with_wire(w);
        }
        let (shared, handle) = solstice_iop::testing::Shared::new(lan);
        let Some(iop) = self.bus.units.first_mut() else {
            return Err("the bus has no IOP to attach the LAN port to".into());
        };
        // In front of the controller of last resort, moving no other controller.
        iop.attach_before_last(Box::new(shared))?;
        self.lan = Some(handle);
        Ok(())
    }

    /// Attach the 2617 LAN IOP: an IOP of its own at card position `card` ([`CardIop`]), its
    /// Resource Scan Table `resources` (the IOP, its adapter and its port), its adapter's
    /// address `mac` and its wire.  Its controller serves the connections the system opens to
    /// the card's unit, in front of the controller of last resort.
    pub fn attach_lan_iop(
        &mut self,
        card: u8,
        resources: Vec<DeclaredResource>,
        wire: Option<Box<dyn solstice_devices::EthernetPort>>,
        mac: [u8; 6],
    ) -> Result<(), String> {
        use solstice_iop::acme::risc::{Lan2617Ioa, CARD_LID, CARD_TYPE};
        let topology = Topology::new(
            resources
                .into_iter()
                .map(|d| {
                    let mut r = Resource::storage(d.key, &d.ccin, &d.model, &d.serial);
                    r.operational = d.operational;
                    r.unit_address_format = d.unit_address_format;
                    r.wide = d.wide;
                    r
                })
                .collect(),
        );
        let mut lan = Lan2617Ioa::new(card, IopControlIoa::new(topology), mac);
        if let Some(w) = wire {
            lan = lan.with_wire(w);
        }
        let (shared, handle) = solstice_iop::testing::Shared::new(lan);
        let Some(iop) = self.bus.units.first_mut() else {
            return Err("the bus has no IOP to put the LAN IOP beside".into());
        };
        if iop.cards.iter().any(|c| c.card == card) {
            return Err(format!("card position {card} holds an IOP already"));
        }
        iop.attach_before_last(Box::new(shared))?;
        iop.cards.push(CardIop::new(card, CARD_TYPE, CARD_LID));
        self.lan_iop = Some(handle);
        Ok(())
    }

    /// The Ethernet port's counters and its wire's description, if it is attached (see
    /// `LanIoa::report`).
    pub fn lan_report(&self) -> Option<(Vec<(&'static str, u64)>, String)> {
        if let Some(l) = &self.lan_iop {
            let l = l.borrow();
            return Some((l.report(), l.wire_description()));
        }
        self.lan.as_ref().map(|l| {
            let l = l.borrow();
            (l.report(), l.wire_description())
        })
    }

    /// The Ethernet port's `(frames in, frames out)`, if it is attached: the front panel's
    /// LAN meters, sampled every service tick, so two fields and no report.
    pub fn lan_frames(&self) -> Option<(u64, u64)> {
        if let Some(l) = &self.lan_iop {
            return Some(l.borrow().frames());
        }
        self.lan.as_ref().map(|l| {
            let l = l.borrow();
            (l.frames_in, l.frames_out)
        })
    }

    /// Why the Ethernet port is not quiet, if it is attached (see `LanIoa::busy_reasons`).
    pub fn lan_busy_reasons(&self) -> Vec<String> {
        self.lan.as_ref().map(|l| l.borrow().busy_reasons()).unwrap_or_default()
    }

    /// One bus, one unit, and the controller of last resort; the real controllers attach
    /// in front of it.
    pub fn new(bus_no: u8, unit: BusUnit, ccin: u32) -> BusBridge {
        let mut iop = Iop::new(bus_no, unit, Declared::new(ccin, "declared — the machine's IOP CCIN"));
        // The controller of last resort HALTS on the first command it is reached with:
        // a controller that completed every command would hide a missing attach.
        iop.ioas.push(Box::new(LastResortIoa));
        BusBridge {
            bus: SpdBus::new(bus_no).with_unit(iop),
            sink: Outbox::new(),
            workstation: None,
            storage: None,
            control: None,
            lan: None,
            lan_iop: None,
            rst_record: Vec::new(),
        }
    }

    /// One direct-store write, exactly as the guest made it.  Every register of
    /// the window comes through here, not only the doorbell: that is how the
    /// bus learns its interrupt-stack base, and it is the whole of its input.
    /// Put the service processor on the bus as its units 0 and 1 (the hardware environment): a CE
    /// message to those units is answered from the service processor's own table.
    pub fn attach_service_processor(&mut self, sp: crate::machine::ServiceProcessorHandle, battery: Option<crate::machine::BatteryClockHandle>) {
        self.bus.attach_service_processor(Box::new(SpOnTheBus { sp, battery }));
        // with the service processor on the bus as units 0 and 1, a device-originated record
        // names the IOP's own unit: V4R3 hands a unit-0 record to the service processor's own
        // router, so the IOP's storage request and +RSP(ACTLU) were never taken; V4R4 and V4R5
        // route either to the IOP
        for iop in &mut self.bus.units {
            iop.inbound_unit = solstice_bus::declared::Declared::new(
                iop.unit,
                "derived — the hardware environment: units 0 and 1 are the service processor's, so a device-originated record names the IOP's own unit",
            );
        }
    }

    pub fn store<P: Processor>(&mut self, cpu: &mut P, ea: u64, val: u64, step: u64) {
        let mut mem = CpuMemory { cpu };
        self.bus.store(ea, val, step, &mut mem, &mut self.sink);
    }

    pub fn tick<P: Processor>(&mut self, cpu: &mut P, step: u64) {
        let mut mem = CpuMemory { cpu };
        self.bus.tick(step, &mut mem, &mut self.sink);
    }

    /// Attach the storage controller: the real `StorageIoa` over the real
    /// devices, in FRONT of the catch-all stub, so a storage connection is
    /// answered by the port and everything else still composes a record.
    ///
    /// `iso` is the optical medium (empty = no disc); `optical_declared` says the topology
    /// declares the drive, so with no disc an EMPTY drive is attached (media present clear)
    /// rather than none; `disks` are the disk units in declaration order, and
    /// `load_source_disk` is the index of the load-source disk among them (the unit the
    /// declaration flags); `optical_address` and `tape_address` are the optical and tape units'
    /// addresses on the controller (0: none).
    ///
    /// Returns the lines the trace needs about the HOST files it took: today,
    /// that a stale DASD lock was taken over and whose it was.  Empty on the
    /// ordinary path.
    #[allow(clippy::too_many_arguments)]
    pub fn attach_storage(&mut self, medium: Option<&Path>, disks: Vec<DiskAttach>,
                          optical_declared: bool, cartridge: Option<&Path>, tape_declared: bool,
                          load_source: UnitKind, load_source_disk: usize, optical_address: u16, tape_address: u16)
                          -> Result<Vec<String>, StorageRefusal> {
        let mut notes: Vec<String> = Vec::new();
        let shown = |p: Option<&Path>| p.map_or(String::new(), |p| p.display().to_string());
        let mut ioa = StorageIoa::new()
            .with_declared_optical(medium, optical_declared)
            .map_err(|e| StorageRefusal::of(format!("optical medium {}: {e}", shown(medium))))?
            .with_declared_tape(cartridge, tape_declared)
            .map_err(|e| StorageRefusal::of(format!("tape cartridge {}: {e}", shown(cartridge))))?
            .with_load_source(load_source)
            .with_load_source_disk(load_source_disk)
            .with_unit_addresses(optical_address, tape_address);
        if let Some(t) = ioa.tape_state() {
            notes.push(format!("tape unit: {t}"));
        }
        for disk in disks {
            let geom = solstice_devices::DiskGeometry {
                sectors: disk.sectors,
                ..solstice_devices::dasd::default_geometry()
            };
            let d = match &disk.image {
                None => DasdUnit::with_geometry(disk.model, geom),
                Some(p) => {
                    // `fresh` recreates the image; the Reallocation Control Page is written
                    // either way, which is what makes an empty unit read as formatted.
                    let img = if disk.fresh {
                        solstice_devices::dasd::DasdImage::open_fresh(p, geom, true)
                    } else {
                        solstice_devices::dasd::DasdImage::open(p, geom, true)
                    }
                    .map_err(|e| StorageRefusal::of(format!("DASD image {}: {e}", p.display())))?;
                    if let Some(n) = img.lock_note() {
                        notes.push(n.to_string());
                    }
                    if let Some(n) = img.fold_note() {
                        notes.push(n.to_string());
                    }
                    DasdUnit::on_image(disk.model, img).with_write_through(true)
                }
            };
            ioa = ioa.with_disk_at(disk.address, Box::new(d));
        }
        let (shared, handle) = solstice_iop::testing::Shared::new(ioa);
        self.storage = Some(handle);
        if let Some(iop) = self.bus.units.first_mut() {
            iop.ioas.insert(0, Box::new(shared));
        }
        Ok(notes)
    }

    /// Release every HOST file the bus holds: the DASD image and its lock file,
    /// the optical medium.  Returns one line per device released.
    ///
    /// `DasdImage`'s lock is released by `Drop`, and an object owned by the embedding
    /// interpreter may never be dropped -- so the system calls this on every stop path, which
    /// makes the release happen at a point it controls rather than at a teardown it does
    /// not.
    ///
    /// It detaches the DEVICES, not the bus: the controller keeps its counters
    /// (the report is printed from them) and a command arriving afterwards
    /// finds no unit and HALTS -- `StorageIoa::unit_for` says "no such unit is
    /// attached" -- rather than being quietly answered.
    pub fn detach_devices(&mut self) -> Vec<String> {
        let mut out = match self.storage.as_ref() {
            Some(s) => s.borrow_mut().detach_devices(),
            None => Vec::new(),
        };
        if let Some(lan) = self.lan.as_ref() {
            out.extend(lan.borrow_mut().detach_wire());
        }
        out
    }

    /// Attach the IOP's own control controller and the 2746 workstation
    /// controller, in front of the catch-all stub.
    ///
    /// `0x0aa3` activate goes to the CONTROL one, not the workstation one: both activates
    /// arrive on IPCF connection 1 (selector `0x0005/0x0005`) and the first arrives before
    /// the workstation connection is opened at all.
    /// `retract_answer` / `rh_only_arms` / `resalt_flags` / `resalt_inline_entry` are the
    /// controllers' policies, declared by the system (see `WorkstationIoa::with_policy` and
    /// `IopControlIoa::with_resalt_policy`).
    ///
    /// `display` is the display unit's (device type, model) as the topology declares it --
    /// its CCIN and its resource-table model -- and the station on `station_port` is the
    /// catalog's row for it (`solstice_devices::stations`).  `None` (no display unit
    /// declared) attaches the default station, the 3477 model FC.  A display the catalog
    /// does not describe is REFUSED, before anything is attached: a Resource Scan Table
    /// naming one station while the station itself reports another is not a machine.
    /// Answers the station attached.
    ///
    /// `devices` are the other displays on the twinax station, each `(LU number, device type,
    /// model)`: the device the system configures at port p, switch setting s rides the station
    /// as LU `7p + s`.  Each is the catalog's row for its type and model, refused as the console
    /// is.  `printers` are the LU numbers of the printers on the station: their print data
    /// is answered and reported, never drawn.
    #[allow(clippy::too_many_arguments)]
    pub fn attach_control_and_workstation(
        &mut self,
        station_port: u16,
        resources: Vec<DeclaredResource>,
        vpd_fill: bool,
        retract_answer: &str,
        rh_only_arms: bool,
        kbd_lock: bool,
        resalt_flags: Option<u8>,
        resalt_inline_entry: bool,
        display: Option<(String, String)>,
        devices: Vec<(u8, String, String)>,
        printers: Vec<u8>,
        tape_unit: Option<u32>,
        lan_units: Vec<u32>,
    ) -> Result<&'static solstice_devices::StationModel, String> {
        let station = match &display {
            Some((devtype, model)) => Display5250::declared(devtype, model)
                .map_err(|e| format!("the display unit: {e}"))?,
            None => Display5250::default(),
        };
        let attached = station.station();
        let mut others = Vec::new();
        for (lu, devtype, model) in devices {
            let d = Display5250::declared(&devtype, &model)
                .map_err(|e| format!("the display at LU {lu}: {e}"))?;
            others.push((lu, d));
        }
        // The resource table is GENERATED FROM THE TOPOLOGY, and the topology is
        // what the run declares.  A one-entry stand-in is not a simplification: the D IPL
        // stops before its first doorbell window if the table does not describe the
        // machine.
        let topology = Topology::new(
            resources
                .into_iter()
                .map(|d| {
                    let mut r = Resource::storage(d.key, &d.ccin, &d.model, &d.serial);
                    r.operational = d.operational;
                    r.load_source = d.load_source;
                    r.unit_address_format = d.unit_address_format;
                    r.wide = d.wide;
                    // The tape unit's Read VPD is answered with the record its
                    // enroller reads the density sets from; every other resource
                    // gets the generic one.
                    if tape_unit == Some(d.key) {
                        r.vpd = solstice_iop::declarations::VpdRecord::TapeUnit(Default::default());
                    }
                    // A LAN unit's is answered with its card's record: the 2723's part
                    // number, and the plant its serial names ("10-4000000").
                    if lan_units.contains(&d.key) {
                        r.vpd = solstice_iop::declarations::VpdRecord::card(&d.ccin, &d.serial);
                    }
                    r
                })
                .collect(),
        );
        self.rst_record = topology.rst_reply().unwrap_or_default();
        let mut ws = WorkstationIoa::with_policy(retract_answer, rh_only_arms)
            .with_kbd_lock(kbd_lock)
            .with_display(station_port, Box::new(station));
        for (lu, d) in others {
            ws = ws.with_device(station_port, lu, Box::new(d));
        }
        for lu in printers {
            ws = ws.with_printer(station_port, lu);
        }
        let (shared, handle) = solstice_iop::testing::Shared::new(ws);
        self.workstation = Some(handle);
        let (control, control_handle) =
            solstice_iop::testing::Shared::new(
                IopControlIoa::new(topology)
                    .with_vpd_fill(vpd_fill)
                    .with_resalt_policy(resalt_flags, resalt_inline_entry),
            );
        self.control = Some(control_handle);
        if let Some(iop) = self.bus.units.first_mut() {
            iop.ioas.insert(0, Box::new(shared));
            iop.ioas.insert(0, Box::new(control));
        }
        Ok(attached)
    }

    /// The `0x0332` RST payload this bus declares, exactly as the guest reads it.
    pub fn rst_record(&self) -> &[u8] {
        &self.rst_record
    }

    /// An operator record from the console transport.
    ///
    /// `rec` is the wire record the display produces: row, column, AID, then the modified
    /// fields verbatim.  This is the one call that carries a keystroke across.
    pub fn console_input(&mut self, port: u16, lu: u8, rec: &[u8]) -> String {
        if rec.len() < 3 {
            return "malformed: an operator record is row, column, AID and then its fields".into();
        }
        let inbound = solstice_devices::Inbound {
            row: rec[0],
            col: rec[1],
            aid: rec[2],
            fields: rec[3..].to_vec(),
        };
        match &self.workstation {
            Some(ws) => match ws.borrow_mut().push_input_to(port, lu, inbound) {
                InputOutcome::Accepted => "accepted".into(),
                //  A HELD record is neither accepted nor refused -- the aid is kept pending at
                //  the station until a Read arrives (SA21-9247-06 2-119), and the system keys on
                //  the `held` prefix.
                InputOutcome::HeldPendingAid => format!("held -- {}", InputOutcome::HeldPendingAid.why()),
                //  The record was the operator's system request message (or ended the state):
                //  the system keys on the `sysreq-` prefix.
                o @ InputOutcome::SystemRequestSent => format!("sysreq-sent -- {}", o.why()),
                o @ InputOutcome::SystemRequestCancelled => format!("sysreq-cancelled -- {}", o.why()),
                other => format!("refused -- {}", other.why()),
            },
            None => "no controller: this bus has no workstation IOA".into(),
        }
    }

    /// A key with no aid record from the console transport: `"sysreq"` or `"attn"` (a
    /// TN5250 client sends each as a header-only record, flags `0x0400` / `0x4000`).
    ///
    /// Returns what the controller did, keyed by its first word: `signal`,
    /// `sysreq`, or `refused -- <why>`.
    pub fn console_key(&mut self, port: u16, lu: u8, key: &str) -> String {
        let key = match key {
            "sysreq" => solstice_iop::workstation::HostKey::SysReq,
            "attn" => solstice_iop::workstation::HostKey::Attn,
            other => return format!("refused -- {other:?} is not a key this controller knows (sysreq, attn)"),
        };
        match &self.workstation {
            Some(ws) => ws.borrow_mut().push_key_to(port, lu, key).describe(),
            None => "no controller: this bus has no workstation IOA".into(),
        }
    }

    /// The console's terminal rejected a write it was sent (a TN5250 record with the GDS ERR
    /// flag): `sense` is its four-byte negative response code, `write` the step of the write
    /// the transport last relayed to that client (None: the station's last write); `lu` the
    /// device on the station it came from.
    ///
    /// Returns what the controller did, keyed by its first word: `sent -- <the -RSP>` or
    /// `refused -- <why>`.
    pub fn console_negative(&mut self, port: u16, lu: u8, sense: &[u8], write: Option<u64>) -> String {
        let Ok(sense) = <[u8; 4]>::try_from(sense.get(..4).unwrap_or_default()) else {
            return format!(
                "refused -- a negative response carries a four-byte sense code, and the terminal sent {} byte(s)",
                sense.len()
            );
        };
        match &self.workstation {
            Some(ws) => ws.borrow_mut().push_negative_to(port, lu, sense, write).describe(),
            None => "no controller: this bus has no workstation IOA".into(),
        }
    }

    /// What the display on `port` has on its screen: the 24 rows, the attribute plane, the
    /// commands, the fields and the cursor.  The operator's narration is built from THIS
    /// rather than from a second decode of the same frame.
    pub fn console_screen(&self, port: u16, lu: u8) -> Option<solstice_devices::Rendered> {
        self.workstation.as_ref().and_then(|w| w.borrow().display_render(port, lu))
    }

    /// The datastream that repaints the screen of the display on `port` — what
    /// a client attaching mid-run should be sent.
    pub fn console_image(&self, port: u16, lu: u8) -> Option<Vec<u8>> {
        self.workstation.as_ref().and_then(|w| w.borrow().display_datastream(port, lu))
    }

    /// Turn Text Assist on or off for the display with LU number `lu` on the station on
    /// `port`.  `false` when there is no workstation controller or no such display.
    pub fn set_text_assist(&mut self, port: u16, lu: u8, on: bool) -> bool {
        self.workstation.as_ref().is_some_and(|w| w.borrow_mut().set_text_assist(port, lu, on))
    }

    /// `(the modelled keyboard is locked, records that arrived locked)` — SA21-9247-06
    /// 2-119.
    pub fn kbd_lock_state(&self) -> (bool, u64) {
        self.workstation.as_ref().map(|w| w.borrow().kbd_lock_state()).unwrap_or((false, 0))
    }

    /// The writes answered with a negative response, `(rejected by the display, rejected
    /// by a client)`; `None` with no workstation controller.
    pub fn console_rejections(&self) -> Option<(u64, u64)> {
        self.workstation.as_ref().map(|w| w.borrow().rejections())
    }

    /// What the storage controller has served -- the front panel's activity meters.
    pub fn storage_activity(&self) -> StorageActivity {
        match &self.storage {
            Some(s) => {
                let s = s.borrow();
                StorageActivity {
                    optical_bytes: s.optical_bytes,
                    optical_ops: s.optical_ops,
                    dasd_bytes: s.disk_bytes,
                    dasd_ops: s.disk_ops,
                    sectors_written: s.written_sectors,
                }
            }
            None => StorageActivity::default(),
        }
    }

    /// Bytes and operations the tape unit served.
    pub fn tape_activity(&self) -> (u64, u64) {
        match &self.storage {
            Some(s) => {
                let s = s.borrow();
                (s.tape_bytes, s.tape_ops)
            }
            None => (0, 0),
        }
    }

    /// The operations each disk unit has served, by its index, into `out` (which keeps its
    /// room from one call to the next).
    pub fn dasd_unit_ops(&self, out: &mut Vec<u64>) {
        out.clear();
        if let Some(s) = &self.storage {
            out.extend_from_slice(&s.borrow().disk_unit_ops);
        }
    }

    /// **Everything the front panel samples, in ONE call**: the storage totals, the bus
    /// counters and the live IPCF connection count.
    ///
    /// It is one call because a sampler on another thread must not touch the machine:
    /// the thread that runs it samples and leaves a plain record for the sampler to
    /// read.  One call keeps that one cheap.
    ///
    pub fn sample(&self) -> BusSample {
        let st = self.storage_activity();
        let (tape_bytes, tape_ops) = self.tape_activity();
        let mut out = BusSample {
            optical_bytes: st.optical_bytes,
            optical_ops: st.optical_ops,
            dasd_bytes: st.dasd_bytes,
            dasd_ops: st.dasd_ops,
            sectors_written: st.sectors_written,
            tape_bytes,
            tape_ops,
            ..BusSample::default()
        };
        if let Some(u) = self.bus.units.first() {
            let c = &u.counters;
            out.doorbells = c.doorbells;
            out.answered = c.answered;
            out.posted = c.posted;
            out.declined = c.declined;
            out.suopc = c.suopc;
            out.inbound = c.inbound;
            out.taken = c.taken;
            out.connections = u.conns.len() as u64;
        }
        out
    }

    /// A disc change from the operator: `None` ejects.
    ///
    /// The drive changes its bytes AND the IOP reports the change: a `0x0381` ResAlt
    /// auto-send carrying the 6320 unit's RST entry goes to the guest on the IOP-control
    /// connection (`control.rs`, "the auto-send direction"), which is what makes V4R4 to V5R1
    /// re-recognize the volume; without it their volume table would keep the old disc's
    /// label and directory until the device is varied off and on.  A polling release sees the
    /// change through the drive's Report Status (`solstice_devices::optical`).  The line
    /// returned says whether the report was queued; a swap that could not be reported says so
    /// in words.
    pub fn mount_optical(&mut self, disc: Option<&Path>) -> crate::error::MachineResult<String> {
        let Some(s) = &self.storage else {
            return Err(crate::error::MachineError::new("no storage controller is attached"));
        };
        s.borrow_mut().mount_optical(disc).map_err(crate::error::MachineError::new)?;
        let why = disc.map_or_else(|| "the operator ejected the disc".to_string(), |p| format!("the operator loaded {}", p.display()));
        self.report_optical_change(&why)
    }

    /// Report the optical unit's disc change to the guest: a `0x0381` ResAlt auto-send carrying
    /// the unit's RST entry with the media-changed indicator, whoever changed the disc.  The
    /// line returned says whether the report was queued.
    fn report_optical_change(&mut self, why: &str) -> crate::error::MachineResult<String> {
        let Some(c) = &self.control else {
            return Ok("media change NOT reported: no IOP control controller is attached".into());
        };
        let mut c = c.borrow_mut();
        let Some(unit) = c.topology().optical_unit().cloned() else {
            return Ok(
                "media change NOT reported: the topology declares no 6320 unit (no OPT01 to report for)"
                    .into(),
            );
        };
        let entry = unit
            .entry(0)
            .map_err(|e| crate::error::MachineError::new(format!("the 6320 unit's RST entry cannot be composed: {e}")))?;
        // The MEDIA CHANGED indicator (entry+0x1f bit 0x80, `declarations.rs`
        // RST_FLAG_MEDIA_CHANGED_1F): without it the drive's resource-alter marks the
        // resource "still there" and its re-recognition ends without a read.
        let entry = solstice_iop::declarations::media_changed_entry(entry);
        match c.resource_alter(entry, false, why) {
            Ok(line) => Ok(line),
            Err(e) => Ok(format!("media change NOT reported: {e}")),
        }
    }

    /// A cartridge change from the operator: `None` unloads.  `key` is the tape
    /// unit's resource key (the system names it by key: a 9401-150 reports its tape
    /// unit with a blank type).  The unit changes its records and the IOP reports
    /// the change the way it reports a disc change: a `0x0381` ResAlt auto-send
    /// carrying the unit's RST entry with the media-changed indicator.
    pub fn mount_tape(&mut self, cartridge: Option<&Path>, key: u32) -> crate::error::MachineResult<String> {
        let Some(s) = &self.storage else {
            return Err(crate::error::MachineError::new("no storage controller is attached"));
        };
        s.borrow_mut().mount_tape(cartridge).map_err(crate::error::MachineError::new)?;
        let why = cartridge.map_or_else(|| "the operator unloaded the cartridge".to_string(), |p| format!("the operator loaded {}", p.display()));
        let Some(c) = &self.control else {
            return Ok("cartridge change NOT reported: no IOP control controller is attached".into());
        };
        let mut c = c.borrow_mut();
        let Some(unit) = c.topology().unit_with_key(key).cloned() else {
            return Ok(format!(
                "cartridge change NOT reported: the topology declares no resource with key {key:#010x}"
            ));
        };
        let entry = unit
            .entry(0)
            .map_err(|e| crate::error::MachineError::new(format!("the tape unit's RST entry cannot be composed: {e}")))?;
        let entry = solstice_iop::declarations::media_changed_entry(entry);
        match c.resource_alter(entry, false, &why) {
            Ok(line) => Ok(line),
            Err(e) => Ok(format!("cartridge change NOT reported: {e}")),
        }
    }

    /// The disc change the guest commanded since the last call ([`StorageIoa::take_guest_media`]),
    /// reported to the guest as an operator's change is, with the report's line.  A real
    /// drive's IOP reports the tray's every change; the system's eject waits for it.
    pub fn take_guest_media(&mut self) -> Option<(GuestMedia, String)> {
        let change = self.storage.as_ref().and_then(|s| s.borrow_mut().take_guest_media())?;
        let why = match &change {
            GuestMedia::Ejected => "the system ejected the disc".to_string(),
            GuestMedia::Loaded(p) => format!("the system loaded {}", p.display()),
        };
        let line = self.report_optical_change(&why).unwrap_or_else(|e| format!("media change NOT reported: {e}"));
        Some((change, line))
    }

    /// What the tape unit holds.
    pub fn tape_state(&self) -> Option<String> {
        self.storage.as_ref().and_then(|s| s.borrow().tape_state())
    }

    /// What the disk unit says about its last write.
    pub fn disk_sink(&self) -> String {
        match &self.storage {
            Some(s) => s.borrow().disk_sink(),
            None => "no storage controller".into(),
        }
    }
}

// -- the state file (`solstice_formats::state`)

impl BusBridge {
    /// A snapshot was taken: the disk units start a new generation at their next write.
    pub fn snapshot_epoch(&mut self) {
        if let Some(s) = &self.storage {
            s.borrow_mut().snapshot_epoch();
        }
    }

    /// Each disk unit of the storage controller, in the order they were attached.
    pub fn for_each_disk(&mut self, f: &mut dyn FnMut(&mut dyn solstice_devices::DiskUnit)) {
        if let Some(s) = &self.storage {
            s.borrow_mut().for_each_disk(f);
        }
    }

    /// The bus and every controller and unit on it, the outbox, the RST record declared.  The
    /// typed handles into the controllers are the same objects the bus holds, saved there.
    pub fn save_state(&self, w: &mut solstice_formats::state::Writer, version: u16) -> Result<(), solstice_formats::state::StateError> {
        self.bus.save_state(w, version)?;
        w.put(&self.sink);
        w.bytes(&self.rst_record);
        Ok(())
    }

    /// The state [`BusBridge::save_state`] wrote at `version`.
    pub fn load_state(&mut self, r: &mut solstice_formats::state::Reader, version: u16) -> Result<(), solstice_formats::state::StateError> {
        self.bus.load_state(r, version)?;
        self.sink = r.get()?;
        self.rst_record = r.bytes()?.to_vec();
        Ok(())
    }
}

solstice_formats::state_struct!(BusSample {
    optical_bytes, optical_ops, dasd_bytes, dasd_ops, sectors_written, doorbells, answered, posted, declined,
    suopc, inbound, taken, connections, tape_bytes, tape_ops
});

/// The service processor behind its bus unit: a CE message's twelve bytes are a `CeMessage`,
/// the answer the table gives becomes the ack's return code and payload.  What the simulator
/// environment's interface returns in two steps (the send's rc, then the synchronous
/// acknowledgement's fields) rides here in the one acknowledgement message, so the ack is taken
/// from the device at once.  A time-of-day message asks the system's battery clock first, as
/// the interface path does: the device's clock does not advance by itself, and an IPL anchors
/// the guest's clock on what the read answers.
struct SpOnTheBus {
    sp: crate::machine::ServiceProcessorHandle,
    battery: Option<crate::machine::BatteryClockHandle>,
}

impl ServiceProcessorUnit for SpOnTheBus {
    fn ce_message(&mut self, ce: CeMessageBytes, step: u64) -> CeAnswer {
        use solstice_sp::{CeMessage, Sent};
        let [typ, w4, w8] = ce.words();
        let msg = CeMessage::new(typ, w4, w8);
        // the battery clock as it stands now, before the device's lock is held
        let clock = crate::machine::battery_before(self.battery.as_ref(), &msg, step);
        let mut sp = self.sp.lock().unwrap_or_else(|e| e.into_inner());
        match sp.send_on_the_bus(msg, clock, step) {
            Sent::Acknowledged(ack) => {
                let (w4, w8) = ack.words();
                CeAnswer::Ack(CeAck { rc: 0, w4, w8 })
            }
            // The power-off and the IPL request: the service processor takes the machine; the
            // request stands on the device (`service_processor_power_request`), which the run's
            // end reads, as under the simulator environment.
            Sent::PowerOff => CeAnswer::Takes(SpTakes::PowerOff),
            Sent::Ipl => CeAnswer::Takes(SpTakes::Ipl),
            // A decline is the interface's failing rc, 1, as byte 2 of the ack.
            Sent::Declined(_) => CeAnswer::Ack(CeAck { rc: 1, w4: 0, w8: 0 }),
        }
    }

    fn dma_to_sp(&mut self, bytes: &[u8], sp_addr: SpAddress, step: u64) -> u32 {
        let mut sp = self.sp.lock().unwrap_or_else(|e| e.into_inner());
        sp.dma_to_sp(bytes, sp_addr.get(), step)
    }

    fn dma_from_sp(&mut self, sp_addr: SpAddress, len: usize, step: u64) -> solstice_bus::SpStorageRead {
        let mut sp = self.sp.lock().unwrap_or_else(|e| e.into_inner());
        match sp.dma_from_sp(sp_addr.get(), len, step) {
            Ok(bytes) => solstice_bus::SpStorageRead::Bytes(bytes),
            Err(why) => solstice_bus::SpStorageRead::NotModelled(why),
        }
    }
}
