//! The service processor as bus unit 0 of the CISC machine's bus.
//!
//! **Concepts.**  On a 9402 the service processor (SP) is a 68000 on the MFIOP card.  VLIC
//! reaches it two ways, both bus operations to unit 0:
//!
//! * **its storage**, by command 03 (DMA between main store and the SP's address space): VLIC
//!   reads the I/O configuration table (SP 0x0900), the IPL parameters (0x0A00, 0x0A80), the VPD
//!   area (0x0A24..), 0x0700, 0x0D40, 0x1100, and writes the SRC words to 0x0E80 -- on a
//!   machine whose MFIOP publishes a directory of the SP's storage at 0x0AC0 (the 91xx family:
//!   the D02, the F04) it reads that first and takes the SRC words' address from it
//!   ([`SP_AREA_DIRECTORY`], [`sp_area_directory`]);
//! * **its messages**, on port CE (the maintenance class, `solstice_bus::wire::MAINT_CLASS`):
//!   12 bytes, the function at byte 3 -- the SP's message handler dispatches 0x40-0x5F -- answered by
//!   a CE message with `function | 0x80` and a status byte.  This is the very CE message the RISC
//!   machine's SP takes (`solstice_sp`, `solstice_bus::spunit`): the same type word, `w4`, `w8`;
//!   0x4A shows an SRC (count in `w4`, one word in `w8`, more DMA'd to the SP first), 0x4B clears
//!   it, 0x48 reads the panel, 0x14F/0x4F activate/deactivate a panel function.
//!
//! So this unit is a thin CISC face on the RISC `solstice_sp::ServiceProcessor`: the panel's
//! words, the keylock and the IPL type, the battery clock, the store are the device's, kept in
//! the run's one SP (the same `Arc<Mutex<..>>` the chassis and the control panel hold); what is
//! CISC here is the storage map, the reply format, and the places VLIC wants another answer
//! than the RISC table gives ([`NOT_RISC`]).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

use solstice_sp::{CeMessage, Sent, ServiceProcessor};

use crate::block::be32;
use crate::handover::Poke;
use crate::latency::OPERATOR_DELAY;

/// The SP's storage: 64 KB (the map VLIC reads stays below 0x2000).
pub const SP_STORAGE: usize = 0x1_0000;

/// A field of the SP's storage: where it starts and how many bytes it holds.  A field this crate
/// names lies within the storage: [`SpField::new`] in a constant refuses one that does not, when
/// the crate is compiled.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SpField {
    pub at: usize,
    pub len: usize,
}

impl SpField {
    pub const fn new(at: usize, len: usize) -> SpField {
        assert!(at + len <= SP_STORAGE, "an SP storage field past the storage's end");
        SpField { at, len }
    }

    /// The first byte past the field.
    pub const fn end(self) -> usize {
        self.at + self.len
    }
}

/// A transfer the SP's storage cannot hold: `len` bytes at `at` run past its end.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OutOfStorage {
    pub at: usize,
    pub len: usize,
}

impl std::fmt::Display for OutOfStorage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "SP storage transfer of {:#x} bytes at {:#06x} runs past the storage's {SP_STORAGE:#x} bytes", self.len, self.at)
    }
}

/// The SP's own storage, [`SP_STORAGE`] bytes: what VLIC reads and writes with command 03, and
/// what stays as the system left it across an IPL the SP starts.
#[derive(Clone, PartialEq, Eq)]
pub struct SpStorage(Box<[u8; SP_STORAGE]>);

impl Default for SpStorage {
    fn default() -> Self {
        SpStorage(Box::new([0; SP_STORAGE]))
    }
}

impl std::fmt::Debug for SpStorage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "SpStorage({} KB)", SP_STORAGE >> 10)
    }
}

impl SpStorage {
    /// The storage a state holds; `None` when it is not [`SP_STORAGE`] bytes.
    pub fn of(bytes: &[u8]) -> Option<SpStorage> {
        let b: Box<[u8; SP_STORAGE]> = bytes.to_vec().into_boxed_slice().try_into().ok()?;
        Some(SpStorage(b))
    }

    pub fn bytes(&self) -> &[u8] {
        &self.0[..]
    }

    /// The bytes of a field this crate names.
    pub fn field(&self, f: SpField) -> &[u8] {
        &self.0[f.at..f.end()]
    }

    /// `bytes` into field `f`, from its start (at most the field's length).
    pub fn set(&mut self, f: SpField, bytes: &[u8]) {
        assert!(bytes.len() <= f.len, "{} bytes into a {}-byte SP field", bytes.len(), f.len);
        self.0[f.at..f.at + bytes.len()].copy_from_slice(bytes);
    }

    /// The hand-over contract's SP fields written in; one past the storage's end is refused.
    pub fn poke(&mut self, pokes: &[Poke]) -> Result<(), OutOfStorage> {
        pokes.iter().try_for_each(|p| self.write(p.at as usize, &p.bytes))
    }

    /// Command 03 from the SP: `len` bytes at `at`; past the storage's end, refused.
    pub fn read(&self, at: usize, len: usize) -> Result<&[u8], OutOfStorage> {
        let end = at.checked_add(len).filter(|&e| e <= SP_STORAGE).ok_or(OutOfStorage { at, len })?;
        Ok(&self.0[at..end])
    }

    /// Command 03 to the SP: `bytes` at `at`; past the storage's end, refused.
    pub fn write(&mut self, at: usize, bytes: &[u8]) -> Result<(), OutOfStorage> {
        let len = bytes.len();
        let end = at.checked_add(len).filter(|&e| e <= SP_STORAGE).ok_or(OutOfStorage { at, len })?;
        self.0[at..end].copy_from_slice(bytes);
        Ok(())
    }
}

/// Where VLIC puts the SRC words of a multi-word 0x4A: up to nine words.
pub const SRC_WORDS: SpField = SpField::new(0x0E80, 4 * 9);
/// The SP's directory of its own storage areas, read by the bus manager kernel's IPL
/// (`#BMKERNR`) on the machines whose MFIOP publishes one: eight 8-byte slots, an SP address at
/// +0 and a length at +6, of which VLIC takes slots +08, +18, +20, +28, +30 and +38 as the
/// addresses and lengths of its own table's entries 6, 8, 9, 10, 11 and 12 -- the IPL request
/// area (0x1100), 0x0C00, the staged IPL parameters (0x0E00) and the SRC words (0x0E80) among
/// them.  [`sp_area_directory`] says which MFIOPs, and what the directory holds.
pub const SP_AREA_DIRECTORY: SpField = SpField::new(0x0AC0, 0x40);

/// The SP area directory the MFIOP of card type `card_type` publishes at [`SP_AREA_DIRECTORY`],
/// or `None` where VLIC never reads one.
///
/// Read from V3R2's `#BMKERNR`: its IPL walks a table of thirteen SP areas (address, length,
/// flags) and DMAs those whose flag byte holds every bit of a mask, `A0` by default, which takes
/// 0x0A80, 0x0A00, 0x0700, 0x0900, 0x0D40 and 0x1100 (flags E0/A0) and leaves the directory
/// (0x0AC0, flags 60) and the SRC-side entries (flags C0) to the table's own values.  Its switch
/// on IPL parameters +20, the load-source IOP's card type, sets the mask to `60` for 9143,
/// 9144, 9145, 9146, 2615 and the 915x/917x family: the walk then reads the directory (and SP
/// 0x0000 for 0x80 bytes) and copies its slots over entries 6 and 8-12 -- so on those machines
/// the SP's directory, not the table, says where the SRC words go.  A directory left zero sends
/// the multi-word SRCs to SP 0x0000 and the panel shows them as zeros (public issue #197).
/// For 2507, 2634, 2642 and 2643 the mask stays `A0` and the directory is never read.
///
/// What a real 9146's SP publishes is not measured; the values are the table's own template
/// (the addresses the fixed-map MFIOPs use), which the directory simply confirms.
pub fn sp_area_directory(card_type: u16) -> Option<[u8; 0x40]> {
    let published = matches!(card_type, 0x9143..=0x9146 | 0x2615 | 0x9150 | 0x9152 | 0x9153 | 0x917A..=0x917E);
    if !published {
        return None;
    }
    let mut d = [0u8; 0x40];
    for (slot, at, len) in [(0x08usize, 0x1100u32, 0x0100u16), (0x18, 0x0C00, 0x002A), (0x20, 0x0E00, 0x0040), (0x28, 0x0E80, 0x0040)] {
        d[slot..slot + 4].copy_from_slice(&at.to_be_bytes());
        d[slot + 6..slot + 8].copy_from_slice(&len.to_be_bytes());
    }
    Some(d)
}
/// The function of the SP's message carrying an operator's panel function and Enter: 0x5D, the
/// function at byte 5 (VLIC's bus manager routes it on as an SRM of type 0x80, its SP I/O
/// matches it against the enabled functions and posts `FEF70101` with `+0xF` = the function to
/// the function's handler; that the SP sends exactly this is read from that use, the SP's
/// sending code is not read).
pub const PANEL_FUNCTION_MESSAGE: u8 = 0x5D;
/// Byte 4 of the 0x48 answer: VLIC's SP I/O copies bytes 4-7 into the requester's SRM only when
/// byte 4 is 0xF2 (VLIC relies on it); the meaning ("panel data present") read from that use.
pub const PANEL_DATA_TAG: u8 = 0xF2;

/// **The system VPD the SP keeps.**  VLIC reads SP 0x0A00..0x0A80 at
/// every IPL (command 03) and checks the system serial in it: VLIC compares
/// the 8 bytes at SP **0x0A1C** with the load source's copy; both empty, DST asks for the
/// serial number; the SP's alone set is copied to the load source.
/// VLIC writes the area back with function 0x51: 0x0551 (its w4 is the word VLIC
/// keeps at 0x0A18), 0x0651 (w4 bytes 0-1 = 0x0A2F, w8 bytes 0-2 = 0x0A43: the same in VLIC's
/// image), then the record, 0x2A bytes DMA'd to [`VPD_WRITE_BUFFER`] and 0x0451.  The SP's 0x51
/// handler copies a 0x2A-byte buffer as two
/// 0x15-byte records to 0x0A1C and 0x0A31 and then writes its VPD to non-volatile storage; that
/// the buffer is 0x0C00 and the sub-function is the type's byte 2 are read from that use.  So the
/// SP keeps [`SYSTEM_VPD`] ..
/// its end and serves it back at the next IPL ([`BusEvent::SystemVpd`] tells the chassis).
pub const SYSTEM_VPD: SpField = SpField::new(0x0A18, 0x0A46 - 0x0A18);
/// Where 0x0651 puts its `w4` bytes 0-1 and its `w8` bytes 0-2 (the same in VLIC's image).
pub const SYSTEM_VPD_0651_W4: SpField = SpField::new(0x0A2F, 2);
pub const SYSTEM_VPD_0651_W8: SpField = SpField::new(0x0A43, 3);
/// The two system records VLIC writes with 0x0451, at SP 0x0A1C (0x2A bytes).
pub const SYSTEM_RECORD: SpField = SpField::new(0x0A1C, 0x2A);
/// Where VLIC puts the record before 0x0451 (command 03).
pub const VPD_WRITE_BUFFER: SpField = SpField::new(0x0C00, 0x2A);
/// The system serial: 8 bytes at SP 0x0A1C (VLIC's compare).  Its form: byte 3
/// the plant, bytes 4-7 the sequence, seven hex digits (VLIC formats 0x0A1F as two digits, '-',
/// then the low seven of 0x0A20..0x0A23; the reading is from that use).
pub const SYSTEM_SERIAL: SpField = SpField::new(0x0A1C, 8);
/// The machine type, 4 EBCDIC characters at SP 0x0A31 (the second record), and the model, 4
/// at 0x0A35 (such as `"F02 "` on a 9402 or `" 200"` on a 9404).  VLIC writes back `9401` and 4
/// zero bytes when it finds them empty, and the system-password check then fails (*Verification of
/// System Password Failed*, the panel's type 9401 and a blank model); `9402` `F02 ` passes it.
/// The offsets' meaning is read from that and from the bypass panel's fields.
pub const SYSTEM_TYPE: SpField = SpField::new(0x0A31, 4);
pub const SYSTEM_MODEL: SpField = SpField::new(0x0A35, 4);

/// The system serial as the SP keeps it: plant `PP` and sequence `SSSSSSS`, both hex digits
/// (`"10-1000001"` -> `00 00 00 10 01 00 00 01`).  `None` for a serial that is not in that
/// form (the CISC serial is packed: no letters past F).
pub fn packed_system_serial(serial: &str) -> Option<[u8; 8]> {
    let (plant, seq) = serial.trim().split_once('-')?;
    if plant.len() != 2 || !(1..=7).contains(&seq.len()) {
        return None;
    }
    let p = u8::from_str_radix(plant, 16).ok()?;
    let s = u32::from_str_radix(seq, 16).ok()?;
    let mut out = [0u8; 8];
    out[3] = p;
    out[4..8].copy_from_slice(&s.to_be_bytes());
    Some(out)
}

/// Where this unit answers otherwise than the RISC SP's table, and why (the "not RISC"
/// list, printed in the banner and the doc).
pub const NOT_RISC: [(&str, &str); 2] = [
    (
        "0x48 panel status: byte 4 F2, byte 5 the keylock, bytes 6-7 zero",
        "the RISC ack word is 02 kk 0t 00 (kk the keylock one-hot, t the IPL type); VLIC takes the panel bytes only behind F2 and reads the keylock at byte 5 with the same one-hot code (02 manual); the IPL-type byte's CISC place is not documented, so zero",
    ),
    (
        "a function the RISC table declines is acknowledged rc 0, no data",
        "the SP's message handler replies to every function 0x40-0x5F; each is counted and named in the trace",
    ),
];

/// What the bus's units tell the system (drained after each crossing): the service
/// processor's panel, its taking the machine and its VPD writes, and every unit's trace lines.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BusEvent {
    /// The panel shows `words` (function 11 first) from step `step`.
    Panel { step: u64, words: Vec<u32> },
    /// The panel was cleared.
    Clear { step: u64 },
    /// A trace line.
    Line(String),
    /// The SP takes the machine: the system asked for its power to go, or for an IPL.
    Takes { step: u64, what: Takes, function: u32 },
    /// The scripted operator selected control-panel function `function` and pressed Enter.
    Pressed { step: u64, function: u8 },
    /// The system wrote the system VPD the SP keeps (function 0x51): SP [`SYSTEM_VPD`] ..
    /// its end as it now stands, for the machine's store.
    SystemVpd { step: u64, function: u32, area: Vec<u8> },
}

/// What the service processor takes the machine for ([`BusEvent::Takes`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Takes {
    /// The processor's power goes.
    PowerOff,
    /// The IPL the system asked for, from the parameters it staged.
    Ipl,
}

/// One CE message's answer: the reply message (posted after [`crate::latency::SP_REPLY_STEPS`]), whether
/// the scripted operator was armed (look at the given step), and whether the host must look
/// now (`end_lap`: a time-of-day write the battery clock took, said at the write's step).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SpAnswer {
    pub reply: Option<[u8; 12]>,
    pub look_at: Option<u64>,
    pub end_lap: bool,
}

/// The service processor, bus unit 0.
pub struct SpUnit {
    /// `[log] sp_trace`: every message the SP answers is a line of the trace.
    trace: bool,
    /// The SP's own storage, as VLIC reads and writes it with command 03.
    pub storage: SpStorage,
    /// The run's service processor (the panel, the keylock, the store).
    sp: Arc<Mutex<ServiceProcessor>>,
    /// The panel functions VLIC has activated (0x14F) and not deactivated (0x4F).
    enabled: BTreeSet<u8>,
    /// The scripted operator's selections, in order (`boot --panel-function`).
    script: Vec<u8>,
    /// (function, step of the last 0x14F enabling it) while the scripted operator waits.
    arm: Option<(u8, u64)>,
    /// Functions the RISC table declined that were acknowledged rc 0 anyway.
    pub acknowledged_unmodelled: BTreeMap<u32, u64>,
    /// What the system reads.
    pub events: Vec<BusEvent>,
    /// Panel functions the operator pressed (scripted or through the control panel).
    pub pressed: u64,
    /// The run's battery clock, asked before every time-of-day message: what a read answers,
    /// and what a write sets.  Without one the device answers the clock it was handed.
    battery: Option<solstice_machine::machine::BatteryClockHandle>,
}

/// A CE message's function (its type word, the sub-code at byte 2), as this unit answers it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SpFunction {
    /// 0x4A: show an SRC.
    SrcDisplay,
    /// 0x48: the panel status.
    PanelStatus,
    /// 0x0451 / 0x0551 / 0x0651: a system VPD write.
    SystemVpd(VpdWrite),
    /// 0x14F (activate) / 0x4F (deactivate) a control-panel function.
    PanelFunction { activate: bool },
    /// Every other: the RISC device's table.
    Risc,
}

/// The three parts of a system VPD write (function 0x51).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum VpdWrite {
    /// 0x0451: the record DMA'd to [`VPD_WRITE_BUFFER`] into [`SYSTEM_RECORD`].
    Record,
    /// 0x0551: `w4` at [`SYSTEM_VPD`].
    Word,
    /// 0x0651: `w4` bytes 0-1 and `w8` bytes 0-2 ([`SYSTEM_VPD_0651_W4`], [`SYSTEM_VPD_0651_W8`]).
    Fields,
}

impl SpFunction {
    fn of(typ: u32) -> SpFunction {
        match typ {
            solstice_sp::CE_SRC_DISPLAY => SpFunction::SrcDisplay,
            solstice_sp::CE_PANEL_STATUS => SpFunction::PanelStatus,
            solstice_sp::CE_VPD_WRITE_UNIT => SpFunction::SystemVpd(VpdWrite::Record),
            solstice_sp::CE_VPD_WRITE_WORD => SpFunction::SystemVpd(VpdWrite::Word),
            solstice_sp::CE_VPD_WRITE_FIELDS => SpFunction::SystemVpd(VpdWrite::Fields),
            solstice_sp::CE_PANEL_FUNCTION_ON => SpFunction::PanelFunction { activate: true },
            solstice_sp::CE_PANEL_FUNCTION_OFF => SpFunction::PanelFunction { activate: false },
            _ => SpFunction::Risc,
        }
    }
}

/// The SP's reply to a function, rc 0: `w4`, `w8`, and for the panel status the keylock behind
/// [`PANEL_DATA_TAG`] at bytes 4-5.
struct Ack {
    w4: u32,
    w8: u32,
    panel: Option<u8>,
}

impl Ack {
    fn ok() -> Ack {
        Ack { w4: 0, w8: 0, panel: None }
    }

    /// The reply message to function byte `func`: `00 00 rc func|80 w4 w8`.
    fn message(&self, func: u8) -> [u8; 12] {
        let mut a = [0u8; 12];
        a[3] = func | 0x80;
        a[4..8].copy_from_slice(&self.w4.to_be_bytes());
        a[8..12].copy_from_slice(&self.w8.to_be_bytes());
        if let Some(k) = self.panel {
            a[4] = PANEL_DATA_TAG;
            a[5] = k;
        }
        a
    }
}

impl SpUnit {
    /// The unit's state for a snapshot: its storage, the panel functions VLIC enabled, the
    /// scripted operator's, the ledgers.  (The run's service processor is the host's, saved
    /// beside it.)
    pub fn save_state(&self, w: &mut solstice_formats::state::Writer) {
        w.bytes(self.storage.bytes());
        w.put(&self.enabled);
        w.put(&self.script);
        w.put(&self.arm);
        w.put(&self.acknowledged_unmodelled);
        w.u64(self.pressed);
    }

    pub fn load_state(&mut self, r: &mut solstice_formats::state::Reader) -> Result<(), solstice_formats::state::StateError> {
        let storage = r.bytes()?;
        self.storage = match SpStorage::of(storage) {
            Some(s) => s,
            None => return Err(r.error(&format!("the SP's storage is {} bytes in the state, {SP_STORAGE} here", storage.len()))),
        };
        self.enabled = r.get()?;
        self.script = r.get()?;
        self.arm = r.get()?;
        self.acknowledged_unmodelled = r.get()?;
        self.pressed = r.u64()?;
        Ok(())
    }
}

impl SpUnit {
    /// The unit with its storage holding `pokes` (the hand-over contract's SP fields), over the
    /// run's service processor `sp`; a poke past the storage's end is refused.
    pub fn new(sp: Arc<Mutex<ServiceProcessor>>, pokes: &[Poke], trace: bool) -> Result<SpUnit, OutOfStorage> {
        let mut storage = SpStorage::default();
        storage.poke(pokes)?;
        Ok(SpUnit {
            trace,
            storage,
            sp,
            enabled: BTreeSet::new(),
            script: Vec::new(),
            arm: None,
            acknowledged_unmodelled: BTreeMap::new(),
            events: Vec::new(),
            pressed: 0,
            battery: None,
        })
    }

    /// The run's battery clock: each time-of-day read and write (functions 0x40 and 0x41) asks
    /// it first, as the RISC machine's service processor unit does.
    pub fn attach_battery(&mut self, battery: solstice_machine::machine::BatteryClockHandle) {
        self.battery = Some(battery);
    }

    /// The scripted operator: select each of `functions`, in order, [`OPERATOR_DELAY`] steps after
    /// VLIC enables it.
    pub fn script(&mut self, functions: &[u8]) {
        self.script = functions.to_vec();
    }

    /// The scripted operator's selections still to come.
    pub fn scripted(&self) -> &[u8] {
        &self.script
    }

    /// The panel functions VLIC has enabled now.
    pub fn enabled(&self) -> Vec<u8> {
        self.enabled.iter().copied().collect()
    }

    fn sp(&self) -> std::sync::MutexGuard<'_, ServiceProcessor> {
        self.sp.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// A CE message to the SP (`msg`, 12 bytes as the operation block carries them at
    /// `+0x20`), at step `step`.
    pub fn message(&mut self, msg: &[u8; 12], step: u64) -> SpAnswer {
        let m = CeMessage::new(be32(&msg[0..4]), be32(&msg[4..8]), be32(&msg[8..12]));
        let func = msg[3];
        if self.trace {
            // `[log] sp_trace`: every CE message, as it came
            self.events.push(BusEvent::Line(format!("SP| step {step} CE {:#06x} w4 {:08x} w8 {:08x}", m.typ, m.w4, m.w8)));
        }
        let m = self.ipl_type_write(m, msg[2], step);
        let mut look_at = None;
        let reply = match SpFunction::of(m.typ) {
            SpFunction::SrcDisplay => self.src_display(m, step),
            SpFunction::PanelStatus => Some(self.panel_status(m, step)),
            SpFunction::SystemVpd(write) => self.system_vpd(write, m, step),
            SpFunction::PanelFunction { activate } => {
                look_at = self.panel_function(activate, m.w4 as u8, step);
                self.risc(m, step)
            }
            SpFunction::Risc => self.risc(m, step),
        };
        // a time-of-day write the battery clock took: the host says it at this step
        let end_lap = self.battery.is_some() && m.typ == solstice_sp::CE_TOD_WRITE;
        SpAnswer { reply: reply.map(|a| a.message(func)), look_at, end_lap }
    }

    /// 0x4C sub-code 04..07 = IPL type A..D: VLIC builds the 0x404C message with sub-code 04,
    /// 05, 06 or 07 for an IPL type of C1..C4 ('A'..'D'); sent at the end of Install LIC (0x044C,
    /// the next IPL type A).  The RISC SP takes the IPL type writes as 0x84C..0xB4C (sub-codes
    /// 08..0B): the same request (read from that use), handed on as that.  `sub` is byte 2.
    fn ipl_type_write(&mut self, m: CeMessage, sub: u8, step: u64) -> CeMessage {
        if m.typ & 0xFF != 0x4C || !(4..=7).contains(&sub) {
            return m;
        }
        self.events.push(BusEvent::Line(format!(
            "SP| step {step} function {:#06x}: the next IPL type is {} (VLIC's IPL type write; sub-code {sub:02x} = 04 + A..D)",
            m.typ,
            (b'A' + sub - 4) as char,
        )));
        CeMessage { typ: solstice_sp::CE_IPL_TYPE_WRITES[usize::from(sub - 4)], ..m }
    }

    /// 0x4A: the words, one in line (`w8`), more DMA'd to SP storage [`SRC_WORDS`] first; the
    /// shared device takes them from its pending DMA, handed it here, and its answer (rc 0,
    /// the display performed) is the reply.
    fn src_display(&mut self, m: CeMessage, step: u64) -> Option<Ack> {
        let n = (m.w4 as usize).clamp(1, 9);
        let words: Vec<u32> = if m.w4 == 1 { vec![m.w8] } else { self.storage.field(SRC_WORDS)[..4 * n].chunks(4).map(be32).collect() };
        if m.w4 != 1 {
            let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_be_bytes()).collect();
            self.sp().dma_to_sp(&bytes, SRC_WORDS.at as u64, step);
        }
        self.events.push(BusEvent::Panel { step, words });
        self.risc(m, step)
    }

    /// 0x48, the panel status: the RISC device's word (02 kk 0t 00), as VLIC's service-processor manager reads it
    /// (byte 4 [`PANEL_DATA_TAG`], byte 5 the keylock).
    fn panel_status(&mut self, m: CeMessage, step: u64) -> Ack {
        let word = match self.sp().send_on_the_bus(m, None, step) {
            Sent::Acknowledged(ack) => ack.word(),
            _ => None,
        };
        let mut a = Ack::ok();
        if let Some(w) = word {
            a.panel = Some((w >> 16) as u8 & 0x0F);
        }
        a
    }

    /// Function 0x51: the system VPD ([`SYSTEM_VPD`]), kept in the SP's storage here, where VLIC
    /// reads it back at the next IPL; the answer is the shared table's (the record moved to
    /// [`VPD_WRITE_BUFFER`] handed to it as the DMA it takes, wherever it landed).
    fn system_vpd(&mut self, write: VpdWrite, m: CeMessage, step: u64) -> Option<Ack> {
        match write {
            VpdWrite::Word => self.storage.set(SYSTEM_VPD, &m.w4.to_be_bytes()),
            VpdWrite::Fields => {
                self.storage.set(SYSTEM_VPD_0651_W4, &m.w4.to_be_bytes()[..2]);
                self.storage.set(SYSTEM_VPD_0651_W8, &m.w8.to_be_bytes()[..3]);
            }
            VpdWrite::Record => {
                let rec = self.storage.field(VPD_WRITE_BUFFER).to_vec();
                self.storage.set(SYSTEM_RECORD, &rec);
                self.sp().dma_to_sp(&rec, VPD_WRITE_BUFFER.at as u64, step);
            }
        }
        let area = self.storage.field(SYSTEM_VPD).to_vec();
        self.events.push(BusEvent::Line(format!(
            "SP| step {step} function {:#06x} (system VPD write): SP {:#06x}..{:#06x} now {}, kept",
            m.typ,
            SYSTEM_VPD.at,
            SYSTEM_VPD.end(),
            area.iter().map(|b| format!("{b:02x}")).collect::<String>()
        )));
        self.events.push(BusEvent::SystemVpd { step, function: m.typ, area });
        self.risc(m, step)
    }

    /// 0x14F / 0x4F: activate / deactivate control-panel function `f` (the answer is the shared
    /// table's, which takes both); the step the scripted operator looks again when it waits for
    /// `f`.
    fn panel_function(&mut self, activate: bool, f: u8, step: u64) -> Option<u64> {
        let mut look_at = None;
        if activate {
            self.enabled.insert(f);
            if self.script.first() == Some(&f) {
                self.arm = Some((f, step));
                look_at = Some(step + OPERATOR_DELAY + 1);
            }
        } else {
            self.enabled.remove(&f);
        }
        self.events.push(BusEvent::Line(format!(
            "SP| step {step} panel function {f} ({f:#04x}) {} (enabled now: {:?})",
            if activate { "ACTIVATED by the system" } else { "deactivated" },
            self.enabled
        )));
        look_at
    }

    /// Every other function: the RISC device's answer.  One it declines is acknowledged rc 0
    /// ([`NOT_RISC`]); a power-off or an IPL is the SP taking the machine (no reply).
    fn risc(&mut self, m: CeMessage, step: u64) -> Option<Ack> {
        // the battery clock as it stands now, the write's payload taken: before the device's
        // lock is held
        let clock = solstice_machine::machine::battery_before(self.battery.as_ref(), &m, step);
        let (answer, declined) = match self.sp().send_on_the_bus(m, clock, step) {
            Sent::Acknowledged(ack) => (Ok(ack.words()), None),
            Sent::PowerOff => (Err(Takes::PowerOff), None),
            Sent::Ipl => (Err(Takes::Ipl), None),
            Sent::Declined(why) => (Ok((0, 0)), Some(format!("{why:?}"))),
        };
        let typ = m.typ;
        if let Some(why) = declined {
            *self.acknowledged_unmodelled.entry(typ).or_insert(0) += 1;
            self.events.push(BusEvent::Line(format!(
                "SP| step {step} function {typ:#06x} ({}): the RISC table declines it ({why}); acknowledged rc 0 as the SP's message handler replies (not RISC)",
                solstice_sp::type_name(typ).unwrap_or("unnamed")
            )));
        }
        match answer {
            Ok((w4, w8)) => {
                if typ == solstice_sp::CE_CLEAR_SRC {
                    self.events.push(BusEvent::Clear { step });
                }
                Some(Ack { w4, w8, panel: None })
            }
            Err(what) => {
                self.events.push(BusEvent::Takes { step, what, function: typ });
                None
            }
        }
    }

    /// The scripted operator's look at `step`: `Some(function)` when it presses now (the bus
    /// posts the 0x5D message), else the step to look again.
    pub fn look(&mut self, step: u64) -> Result<Option<u8>, u64> {
        let Some((f, at)) = self.arm else { return Ok(None) };
        if step - at <= OPERATOR_DELAY {
            return Err(at + OPERATOR_DELAY + 1);
        }
        self.arm = None;
        if !self.script.is_empty() {
            self.script.remove(0);
        }
        self.events.push(BusEvent::Pressed { step, function: f });
        self.pressed += 1;
        Ok(Some(f))
    }

    /// The operator selects panel function `f` and presses Enter: the message the SP sends VLIC
    /// (function [`PANEL_FUNCTION_MESSAGE`], `f` at byte 5), or why it is refused -- a function
    /// the system has not enabled does nothing on a real panel.
    pub fn press(&mut self, f: u8) -> Result<[u8; 12], NotEnabled> {
        if !self.enabled.contains(&f) {
            return Err(NotEnabled { function: f, enabled: self.enabled.iter().copied().collect() });
        }
        // the operator pressed what the script waits for: that is the script's press (the
        // script's own would be a second press of the function)
        if self.script.first() == Some(&f) {
            self.script.remove(0);
            self.arm = None;
        }
        self.pressed += 1;
        Ok(panel_function_message(f))
    }
}

/// A panel function pressed that the system has not enabled: a real panel does nothing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NotEnabled {
    /// The function pressed.
    pub function: u8,
    /// The functions the system enables now, ascending.
    pub enabled: Vec<u8>,
}

impl std::fmt::Display for NotEnabled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "control panel function {} is not enabled: the system enables ", self.function)?;
        match self.enabled.as_slice() {
            [] => write!(f, "no function now"),
            all => write!(f, "functions {}", all.iter().map(|n| n.to_string()).collect::<Vec<_>>().join(", ")),
        }
    }
}

impl std::error::Error for NotEnabled {}

/// The SP's message carrying panel function `f` and Enter (`00 00 00 5D 00 f 00..`).
pub fn panel_function_message(f: u8) -> [u8; 12] {
    let mut d = [0u8; 12];
    d[3] = PANEL_FUNCTION_MESSAGE;
    d[5] = f;
    d
}

#[cfg(test)]
mod tests {
    use super::*;
    use solstice_sp::SpDeclaration;

    fn unit() -> (SpUnit, Arc<Mutex<ServiceProcessor>>) {
        let sp = Arc::new(Mutex::new(ServiceProcessor::new(SpDeclaration::default())));
        sp.lock().unwrap().declare_panel(Some(0x2), Some(3));
        (SpUnit::new(sp.clone(), &[Poke { at: 0x0AA0, bytes: vec![0x25, 0x84], why: "a test" }], false).unwrap(), sp)
    }

    fn msg(typ: u32, w4: u32, w8: u32) -> [u8; 12] {
        let mut m = [0u8; 12];
        m[0..4].copy_from_slice(&typ.to_be_bytes());
        m[4..8].copy_from_slice(&w4.to_be_bytes());
        m[8..12].copy_from_slice(&w8.to_be_bytes());
        m
    }

    #[test]
    fn the_storage_map_holds_the_contract() {
        let (mut u, _) = unit();
        assert_eq!(u.storage.read(0x0A9F, 3).unwrap(), &[0, 0x25, 0x84]);
        assert!(u.storage.read(SP_STORAGE - 1, 2).is_err(), "a read past the storage is refused");
        assert!(u.storage.write(SP_STORAGE - 1, &[1, 2]).is_err(), "a write past the storage is refused");
    }

    #[test]
    fn the_sp_area_directory_is_published_by_the_91xx_mfiops_and_names_the_src_words() {
        // #BMKERNR copies slot +28 (address at +0, length at +6) over its table's entry 10, the
        // SRC words: 0x0E80 for 0x40; slot +08 is entry 6, the IPL request area 0x1100 / 0x100
        let d = sp_area_directory(0x9146).expect("the D02's 9146 publishes one");
        assert_eq!(&d[0x28..0x30], &[0, 0, 0x0E, 0x80, 0, 0, 0, 0x40]);
        assert_eq!(&d[0x08..0x10], &[0, 0, 0x11, 0, 0, 0, 0x01, 0]);
        assert_eq!(&d[0x18..0x20], &[0, 0, 0x0C, 0, 0, 0, 0, 0x2A]);
        assert_eq!(&d[0x20..0x28], &[0, 0, 0x0E, 0, 0, 0, 0, 0x40]);
        assert_eq!(&d[0x30..0x40], &[0u8; 0x10], "entries 11 and 12 are empty, as in the table");
        assert!(sp_area_directory(0x9143).is_some(), "the F04's 9143");
        assert!(sp_area_directory(0x2642).is_none(), "the A02's 2642 keeps the fixed map");
        assert!(sp_area_directory(0x2584).is_none());
        let (mut u, _) = unit();
        u.storage.set(SP_AREA_DIRECTORY, &d);
        assert_eq!(u.storage.read(0x0AC0 + 0x28, 8).unwrap(), &[0, 0, 0x0E, 0x80, 0, 0, 0, 0x40]);
    }

    #[test]
    fn an_src_reaches_the_risc_panel_from_sp_storage() {
        let (mut u, sp) = unit();
        u.storage.set(SRC_WORDS, &[0xA6, 0x00, 0x60, 0x01, 0x00, 0x0B, 0x7A, 0x00, 0x80, 0xFF, 0x03, 0x8C]);
        let a = u.message(&msg(0x4A, 3, 0), 1_614_438);
        assert_eq!(a.reply.unwrap()[..4], [0, 0, 0, 0xCA], "rc 0, function | 0x80");
        assert_eq!(u.events, vec![BusEvent::Panel { step: 1_614_438, words: vec![0xA600_6001, 0x000B_7A00, 0x80FF_038C] }]);
        let p = sp.lock().unwrap().panel().clone();
        assert_eq!(p.words[..3], [0xA600_6001, 0x000B_7A00, 0x80FF_038C]);
        assert_eq!(p.last_src, Some((0xA600_6001, 1_614_438)));
        // the answer is the shared table's: performed, nothing acknowledged in its stead
        assert_eq!(u.acknowledged_unmodelled.len(), 0);
        assert_eq!(sp.lock().unwrap().counters().by_type[&0x4A].performed, 1);
    }

    #[test]
    fn the_panel_status_carries_the_keylock_behind_f2() {
        let (mut u, sp) = unit();
        assert_eq!(u.message(&msg(0x48, 0, 0), 5).reply.unwrap(), [0, 0, 0, 0xC8, 0xF2, 0x02, 0, 0, 0, 0, 0, 0]);
        sp.lock().unwrap().set_keylock(0x4);
        assert_eq!(u.message(&msg(0x48, 0, 0), 6).reply.unwrap()[4..6], [0xF2, 0x04]);
    }

    #[test]
    fn a_function_is_pressed_only_when_the_system_enabled_it() {
        let (mut u, _) = unit();
        assert_eq!(u.press(23), Err(NotEnabled { function: 23, enabled: vec![] }));
        assert_eq!(u.message(&msg(0x14F, 23, 0), 10).reply.unwrap()[..4], [0, 0, 0, 0xCF], "rc 0");
        assert_eq!(u.press(23).unwrap(), [0, 0, 0, 0x5D, 0, 23, 0, 0, 0, 0, 0, 0]);
        assert_eq!(u.message(&msg(0x4F, 23, 0), 11).reply.unwrap()[..4], [0, 0, 0, 0xCF], "rc 0");
        let refused = u.press(23).unwrap_err();
        assert_eq!(refused.to_string(), "control panel function 23 is not enabled: the system enables no function now");
        // the answer is the shared table's: it performed both, nothing declined
        assert_eq!(u.acknowledged_unmodelled.len(), 0);
        let sp = u.sp.lock().unwrap();
        let c = &sp.counters().by_type;
        assert_eq!((c[&0x14F].performed, c[&0x4F].performed), (1, 1));
    }

    #[test]
    fn the_system_vpd_write_is_kept_where_the_next_ipl_reads_it() {
        let (mut u, _) = unit();
        let mut rec = vec![0u8; SYSTEM_RECORD.len];
        rec[..8].copy_from_slice(&packed_system_serial("10-1000001").unwrap());
        rec[0x12] = 3;
        u.message(&msg(0x0551, 0xD343_938E, 0), 1);
        u.storage.set(VPD_WRITE_BUFFER, &rec);
        assert_eq!(u.message(&msg(0x0451, 0, 0), 2).reply.unwrap()[..4], [0, 0, 0, 0xD1], "rc 0");
        assert_eq!(u.storage.field(SYSTEM_SERIAL), &[0, 0, 0, 0x10, 0x01, 0, 0, 0x01]);
        assert_eq!(&u.storage.field(SYSTEM_VPD)[..4], &[0xD3, 0x43, 0x93, 0x8E]);
        let kept: Vec<_> = u.events.iter().filter_map(|e| if let BusEvent::SystemVpd { area, .. } = e { Some(area.clone()) } else { None }).collect();
        assert_eq!(kept.len(), 2);
        assert_eq!(kept[1], u.storage.field(SYSTEM_VPD));
        assert_eq!(u.acknowledged_unmodelled.len(), 0, "no longer declined");
        // the answer is the shared table's: it performed both, and keeps the moved record
        let sp = u.sp.lock().unwrap();
        let c = &sp.counters().by_type;
        assert_eq!((c[&0x0551].performed, c[&0x0451].performed), (1, 1));
        assert_eq!(sp.nv()[&0x0451], rec);
    }

    #[test]
    fn a_packed_serial_is_hex_digits_only() {
        assert_eq!(packed_system_serial("00-0ABCDEF"), Some([0, 0, 0, 0, 0x00, 0xAB, 0xCD, 0xEF]));
        assert_eq!(packed_system_serial("10-ZZZZZ"), None);
        assert_eq!(packed_system_serial("1000001"), None);
    }

    #[test]
    fn the_scripted_operator_presses_after_the_delay() {
        let (mut u, _) = unit();
        u.script(&[23, 24]);
        assert_eq!(u.message(&msg(0x14F, 22, 0), 100).look_at, None);
        assert_eq!(u.message(&msg(0x14F, 23, 0), 200).look_at, Some(200 + OPERATOR_DELAY + 1));
        assert_eq!(u.look(300), Err(200 + OPERATOR_DELAY + 1));
        assert_eq!(u.look(200 + OPERATOR_DELAY + 1), Ok(Some(23)));
        assert_eq!(u.scripted(), &[24]);
        assert_eq!(u.look(1_000_000), Ok(None));
    }

    /// A battery clock that answers one time and notes what it was asked.
    struct Stub {
        asked: Vec<(u32, u32, u32)>,
        now: solstice_sp::ClockFields,
    }

    impl solstice_machine::machine::BatteryClock for Stub {
        fn before(&mut self, typ: u32, w4: u32, w8: u32, _time_base: u64) -> Option<solstice_sp::ClockFields> {
            self.asked.push((typ, w4, w8));
            Some(self.now)
        }
    }

    /// With the run's battery clock attached, a time-of-day read answers what the clock says
    /// now, and a write is handed to the clock with its payload; other functions do not ask it.
    #[test]
    fn a_time_of_day_message_asks_the_battery_clock_first() {
        let (mut u, sp) = unit();
        let now = solstice_sp::ClockFields { year: 2026, month: 10, day: 23, hour: 12, minute: 34, second: 56 };
        let stub = Arc::new(Mutex::new(Stub { asked: Vec::new(), now }));
        u.attach_battery(stub.clone());
        let read = u.message(&msg(0x40, 0, 0), 7);
        let reply = read.reply.unwrap();
        let (w4, w8) = now.tod_ack_words();
        assert_eq!((be32(&reply[4..8]), be32(&reply[8..12])), (w4, w8));
        assert!(!read.end_lap, "a read leaves the lap as it is");
        assert!(u.message(&msg(0x41, 0x2026_3412, 0x1200_2310), 8).end_lap, "a write: the host looks at its step");
        assert!(!u.message(&msg(0x48, 0, 0), 9).end_lap);
        assert_eq!(stub.lock().unwrap().asked, [(0x40, 0, 0), (0x41, 0x2026_3412, 0x1200_2310)]);
        assert_eq!(sp.lock().unwrap().clock(), Some(now));
    }

    /// Without a battery clock a time-of-day write is the device's alone: nothing for the host.
    #[test]
    fn a_time_of_day_write_without_a_battery_clock_keeps_the_lap() {
        let (mut u, _sp) = unit();
        assert!(!u.message(&msg(0x41, 0x2026_3412, 0x1200_2310), 8).end_lap);
    }

    #[test]
    fn an_ipl_type_write_sets_the_next_ipl_type() {
        let (mut u, sp) = unit();
        let mut m = msg(0x044C, 0, 0);
        m[2] = 0x04;
        let a = u.message(&m, 10);
        assert_eq!(a.reply.map(|r| r[2]), Some(0), "status 0");
        assert_eq!(sp.lock().unwrap().ipl_type(), Some(0), "IPL type A");
    }

    #[test]
    fn a_press_of_the_scripted_function_is_the_scripts() {
        let (mut u, _sp) = unit();
        u.script(&[24]);
        u.message(&msg(0x14F, 24, 0), 100);
        assert!(u.press(24).is_ok());
        assert_eq!(u.scripted(), &[] as &[u8]);
        assert_eq!(u.look(100 + OPERATOR_DELAY + 1), Ok(None));
    }
}
