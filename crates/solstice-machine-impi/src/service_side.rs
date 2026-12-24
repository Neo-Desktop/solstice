//! The service side of the CISC bus: what answers for bus unit 0 (the service processor) and
//! bus unit 1 (the MFIOP), and what the run asks of them -- its storage, the control panel,
//! the media, the disks, the state.
//!
//! The bus and the run reach that side through the roles here, never through the units that
//! stand in for it, so one machine model can put another implementation behind the same roles.
//!
//! [`ServiceSide::Own`] is the 9404 B10's 2507 on its own code ([`crate::mfiop_2507`]): bus
//! unit 0's messages and storage are the card's, the card is the system's I/O processor, and
//! the panel's functions and a media change reach the card's own panel and tape unit.  A state
//! (a snapshot of the card) is not carried yet, and neither is what the card's code asks for
//! that the model has no answer to: each stops the run with a named [`NotYet`] (held until the
//! bus takes it, [`ServiceSide::take_stop`]).

use std::collections::BTreeMap;
use std::path::Path;

use solstice_bus::wire::{DirectSelect, IPL_CLASS, MAINT_CLASS, OLC_ANSWER};
use solstice_cpu_impi::address::{Step, VirtualAddress};
use solstice_cpu_impi::system::{BusIo, Inbound};
use solstice_formats::state::{Reader, StateError, Writer};

use crate::handover::Poke;
use crate::latency::{IOP_REPLY_STEPS, SP_REPLY_STEPS, SP_START_STEPS};
use crate::mfiop::{src_code, Mfiop, Route, Translation};
use crate::mfiop_2507::{Card2507, NotYet};
use crate::sp::{panel_function_message, BusEvent, NotEnabled, SpField, SpStorage, SpUnit};

/// The service side of the bus.
pub enum ServiceSide {
    /// Two stand-ins: the service processor unit and the MFIOP, each answering for its bus unit.
    StandIn {
        /// Bus unit 0, the service processor.
        sp: SpUnit,
        /// Bus unit 1, the MFIOP (boxed: it is by far the larger side).
        mfiop: Box<Mfiop>,
    },
    /// The B10's 2507 on its own code: bus unit 0 to the system, and its I/O processor.
    Own(Box<Card2507>),
}

/// Why a press of the control panel did nothing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PressRefused {
    /// The system has not enabled the function.
    NotEnabled(NotEnabled),
    /// The card's panel is not pressed this way yet.
    NotYet(NotYet),
    /// The machine's panel has no keys of its own.
    NoKeys,
    /// The card's own panel cannot do it at its keylock: why.
    Panel(String),
}

impl std::fmt::Display for PressRefused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PressRefused::NotEnabled(n) => write!(f, "{n}"),
            PressRefused::NotYet(n) => write!(f, "{n}"),
            PressRefused::Panel(why) => write!(f, "{why}"),
            PressRefused::NoKeys => write!(f, "the stand-in service processor's panel takes whole requests (keylock, ipl-type, ipl, power, cpfunction); the keys are the panel's of a 2507 on its own code"),
        }
    }
}

impl From<NotEnabled> for PressRefused {
    fn from(n: NotEnabled) -> PressRefused {
        PressRefused::NotEnabled(n)
    }
}

/// What the stand-in counts and the card does not: nothing.
static NONE_SERVED: BTreeMap<(Option<Route>, u16), u64> = BTreeMap::new();
static NONE_TRANSLATED: BTreeMap<Translation, u64> = BTreeMap::new();

/// The card's role not carried yet, held for the bus.
fn not_yet(card: &mut Card2507, role: &str) {
    card.hold(NotYet(role.to_string()));
}

/// The bus and the unit's events: drained into the bus's ordered list.
impl ServiceSide {
    /// Whether events the run has not taken are held (a state is not taken then).
    pub fn holds_events(&self) -> bool {
        match self {
            ServiceSide::StandIn { sp, .. } => !sp.events.is_empty(),
            ServiceSide::Own(card) => card.holds_events(),
        }
    }

    /// The events and lines since the last call, onto `into` in the order the units said them:
    /// the service processor's, then the MFIOP's lines.
    pub fn drain_events(&mut self, into: &mut Vec<BusEvent>) {
        match self {
            ServiceSide::StandIn { sp, mfiop } => {
                into.append(&mut sp.events);
                into.extend(std::mem::take(&mut mfiop.lines).into_iter().map(BusEvent::Line));
            }
            ServiceSide::Own(card) => {
                into.extend(card.take_lines().into_iter().map(|(_, l)| BusEvent::Line(l)));
                into.append(&mut card.events);
            }
        }
    }

    /// A role of the side's that stopped the run, once: the bus stops with it.
    pub fn take_stop(&mut self) -> Option<String> {
        match self {
            ServiceSide::StandIn { .. } => None,
            ServiceSide::Own(card) => card.take_stop().map(|n| n.to_string()),
        }
    }

    /// Run the side's own code up to the machine's time (the stand-ins have none).
    pub fn advance(&mut self, io: &mut dyn BusIo) {
        match self {
            ServiceSide::StandIn { .. } => {}
            ServiceSide::Own(card) => card.advance(io),
        }
    }

    /// The side's state for a snapshot: the service processor unit's, then the MFIOP's.
    pub fn save_state(&self, w: &mut Writer) -> Result<(), StateError> {
        match self {
            ServiceSide::StandIn { sp, mfiop } => {
                sp.save_state(w);
                mfiop.save_state(w)
            }
            ServiceSide::Own(_) => Err(StateError::new(NotYet("a state of the 2507".into()).to_string())),
        }
    }

    /// The state [`ServiceSide::save_state`] wrote.
    pub fn load_state(&mut self, r: &mut Reader) -> Result<(), StateError> {
        match self {
            ServiceSide::StandIn { sp, mfiop } => {
                sp.load_state(r)?;
                mfiop.load_state(r)
            }
            ServiceSide::Own(_) => Err(r.error(&NotYet("a state of the 2507".into()).to_string())),
        }
    }
}

/// Bus unit 0's roles: the messages the system sends the service processor, and its storage.
impl ServiceSide {
    /// A CE message, functions 0x40-0x5F, to the service processor (`data` as the operation
    /// block carries it, `st` the completion already stored): its answer, its reply posted
    /// [`SP_REPLY_STEPS`] later when the message was sent (`st` 03).
    pub fn service_message(&mut self, data: &[u8; 12], st: u8, step: Step, io: &mut dyn BusIo) {
        match self {
            ServiceSide::StandIn { sp, .. } => {
                let a = sp.message(data, step.get());
                if let Some(at) = a.look_at {
                    io.look_at(Step(at));
                }
                if a.end_lap {
                    io.end_lap();
                }
                if let (Some(reply), 0x03) = (a.reply, st) {
                    io.post(step + SP_REPLY_STEPS, Inbound::Message { unit: 0, function: reply[3], src: src_code(MAINT_CLASS), ua: 0, data: Some(reply) });
                }
            }
            // the card's code answers, when it does
            ServiceSide::Own(card) => card.message(MAINT_CLASS, data, io),
        }
    }

    /// The system's OLC (CF 0x71, `data` as the operation block carries it) to the service
    /// processor: the start ("continue") message posted, and the line the bus's trace carries
    /// for it.
    pub fn olc(&mut self, data: &[u8; 12], step: Step, io: &mut dyn BusIo) -> Option<String> {
        match self {
            ServiceSide::StandIn { .. } => {
                // the SP's start message, CE 0x70, rest zero (as the SP's own IPL code sends it;
                // = RISC's OLC_ANSWER); its timing chosen here
                let line = format!("SP| step {step} OLC (CF 0x71) from the system: the start message CE 0x70 follows");
                io.post(step + SP_START_STEPS, Inbound::Message { unit: 0, function: OLC_ANSWER, src: src_code(MAINT_CLASS), ua: 0, data: None });
                Some(line)
            }
            ServiceSide::Own(card) => {
                card.message(IPL_CLASS, data, io);
                None
            }
        }
    }

    /// Command 03 into the service processor's storage: `bytes` at `at`.
    pub fn write_storage(&mut self, at: usize, bytes: &[u8]) -> Result<(), String> {
        match self {
            ServiceSide::StandIn { sp, .. } => sp.storage.write(at, bytes).map_err(|e| e.to_string()),
            ServiceSide::Own(card) => card.write_storage(at, bytes).map_err(|e| e.to_string()),
        }
    }

    /// Command 03 out of the service processor's storage: `len` bytes at `at`.
    pub fn read_storage(&self, at: usize, len: usize) -> Result<&[u8], String> {
        match self {
            ServiceSide::StandIn { sp, .. } => sp.storage.read(at, len).map_err(|e| e.to_string()),
            ServiceSide::Own(card) => card.read_storage(at, len).map_err(|e| e.to_string()),
        }
    }

    /// A field of the service processor's storage (on the card: its storage at the field's
    /// address, as command 03 reaches it).
    pub fn storage_field(&self, f: SpField) -> &[u8] {
        match self {
            ServiceSide::StandIn { sp, .. } => sp.storage.field(f),
            ServiceSide::Own(card) => card.read_storage(f.at, f.len).unwrap_or(&[]),
        }
    }

    /// A field of the service processor's storage set (the IPL's hand-over).
    pub fn set_storage_field(&mut self, f: SpField, bytes: &[u8]) {
        match self {
            ServiceSide::StandIn { sp, .. } => sp.storage.set(f, bytes),
            ServiceSide::Own(card) => not_yet(card, &format!("a field of the card's storage set from outside it ({:#06x})", f.at)),
        }
    }

    /// The IML's fields over the service processor's storage.
    pub fn poke_storage(&mut self, pokes: &[Poke]) -> Result<(), String> {
        match self {
            ServiceSide::StandIn { sp, .. } => sp.storage.poke(pokes).map_err(|e| e.to_string()),
            ServiceSide::Own(_) => Err(NotYet("the IML's fields poked into the card's storage".into()).to_string()),
        }
    }

    /// The service processor's storage as it is now: what it keeps when the IPL ends; `None`
    /// where the service processor is a card that itself outlives the IPL.
    pub fn storage_kept(&self) -> Option<SpStorage> {
        match self {
            ServiceSide::StandIn { sp, .. } => Some(sp.storage.clone()),
            ServiceSide::Own(_) => None,
        }
    }

    /// The service processor's storage as an earlier IPL left it, in place of this IPL's.
    pub fn resume_storage(&mut self, kept: SpStorage) {
        match self {
            ServiceSide::StandIn { sp, .. } => sp.storage = kept,
            ServiceSide::Own(card) => not_yet(card, "an earlier IPL's service processor storage put into the card"),
        }
    }

    /// The run's battery clock, for the time-of-day messages (the card keeps its own).
    pub fn attach_battery(&mut self, battery: solstice_machine::machine::BatteryClockHandle) {
        match self {
            ServiceSide::StandIn { sp, .. } => sp.attach_battery(battery),
            ServiceSide::Own(_) => {}
        }
    }
}

/// The control panel's roles.
impl ServiceSide {
    /// The operator selects panel function `f` and presses Enter: the message to post on the
    /// processor now (`None`: the card's panel takes the keys and its code tells the system),
    /// or why the panel does nothing.
    pub fn press(&mut self, f: u8) -> Result<Option<Inbound>, PressRefused> {
        match self {
            ServiceSide::StandIn { sp, .. } => {
                let d = sp.press(f)?;
                Ok(Some(Inbound::Message { unit: 0, function: d[3], src: src_code(MAINT_CLASS), ua: 0, data: Some(d) }))
            }
            ServiceSide::Own(card) => {
                card.select_function(f).map_err(PressRefused::Panel)?;
                Ok(None)
            }
        }
    }

    /// The keylock turned or an IPL type selected while the system runs: on a 2507 on its own
    /// code at the card's panel (the line, or why not); `None` on the stand-in, whose panel is
    /// the run's.
    pub fn own_panel_selection(&mut self, keylock: Option<bool>, ipl_type: Option<u8>) -> Option<Result<String, String>> {
        match self {
            ServiceSide::StandIn { .. } => None,
            ServiceSide::Own(card) => Some(card.panel_selection(keylock, ipl_type)),
        }
    }

    /// The operator presses one key of the card's own panel once: what the panel showed when
    /// the press was asked for, or why there is no key to press.
    pub fn press_key(&mut self, key: crate::mfiop_2507::Key) -> Result<String, PressRefused> {
        match self {
            ServiceSide::StandIn { .. } => Err(PressRefused::NoKeys),
            ServiceSide::Own(card) => {
                let shown = card.display();
                card.press_key(key);
                Ok(shown)
            }
        }
    }

    /// The scripted operator's look at `now`: its press posted when it presses now; the step
    /// it wants to be looked at again, if any.
    pub fn look(&mut self, now: u64, io: &mut dyn BusIo) -> Option<u64> {
        match self {
            ServiceSide::StandIn { sp, .. } => match sp.look(now) {
                Ok(Some(f)) => {
                    let d = panel_function_message(f);
                    io.post(io.steps(), Inbound::Message { unit: 0, function: d[3], src: src_code(MAINT_CLASS), ua: 0, data: Some(d) });
                    None
                }
                Ok(None) => None,
                Err(at) => Some(at),
            },
            // the card asks for its own looks ([`Card2507::advance`])
            ServiceSide::Own(card) => {
                card.advance(io);
                None
            }
        }
    }

    /// The scripted operator: select each of `functions`, in order, once the system enables it.
    pub fn script(&mut self, functions: &[u8]) {
        match self {
            ServiceSide::StandIn { sp, .. } => sp.script(functions),
            ServiceSide::Own(card) if !functions.is_empty() => not_yet(card, "a scripted operator's panel functions"),
            ServiceSide::Own(_) => {}
        }
    }

    /// The panel functions the system has enabled now.
    pub fn panel_enabled(&self) -> Vec<u8> {
        match self {
            ServiceSide::StandIn { sp, .. } => sp.enabled(),
            ServiceSide::Own(_) => Vec::new(),
        }
    }

    /// The panel functions pressed (scripted or through the control panel).
    pub fn pressed(&self) -> u64 {
        match self {
            ServiceSide::StandIn { sp, .. } => sp.pressed,
            ServiceSide::Own(_) => 0,
        }
    }
}

/// Bus unit 1's roles: the MFIOP's messages, direct selects and requests.
impl ServiceSide {
    /// A message to bus unit 1 (`unit`, the block's): its answer posted [`IOP_REPLY_STEPS`]
    /// later.  On the card: into its ring, for its code to answer.
    pub fn iop_message(&mut self, port: u8, unit: u8, data: &[u8; 12], step: Step, io: &mut dyn BusIo) {
        match self {
            ServiceSide::StandIn { mfiop, .. } => {
                if let Some((src, f, d)) = mfiop.message(port, data, step.get()) {
                    io.post(step + IOP_REPLY_STEPS, Inbound::Message { unit: 0, function: f, src, ua: unit & 0x1F, data: Some(d) });
                }
            }
            // the bus transport, the IPL class and the maintenance class: the system's walk of
            // the card as one of its I/O processors (CF 01, then CE 70, as V2R1 sends them) is
            // the card's code's to answer
            ServiceSide::Own(card) if port == crate::mfiop_2507::TRANSPORT || port == IPL_CLASS || port == MAINT_CLASS => card.iop_message(port, data, io),
            ServiceSide::Own(card) => not_yet(card, &format!("a message to the card as I/O processor on port {port:02X} (unit {unit}, function {:02X}: {})", data[3], crate::block::hex(data))),
        }
    }

    /// A direct select to a card position no other card answers for: the completion status to
    /// store, and the block's bytes to write, and the line for the trace.
    ///
    /// On the card the bus adapter's hardware answers for its position: the card's code is not
    /// told (inferred: the events register its level-4 handler reads has no bit for an inbound
    /// direct select -- the bus channel's, a message's, the DMA channels' only).  Its immediate
    /// status is the loaded IOP's 0140 (a stand-in's choice: what the adapter composes it from is
    /// not derived); an enable is taken (the card sends as it did before it), a reset of the
    /// running card is not carried yet.  An empty position answers as the stand-in's bus does.
    pub fn direct_select(&mut self, port: u8, mask: u16, step: u64) -> (Option<u8>, Vec<(u64, Vec<u8>)>) {
        match self {
            ServiceSide::StandIn { mfiop, .. } => mfiop.direct_select(port, mask, step),
            ServiceSide::Own(card) => {
                let ds = DirectSelect::of(port);
                let name = ds.map_or("?", |d| d.name());
                let ours = mask & 0x7FFF == 0x4000 >> (crate::mfiop::MFIOP_CARD - 1);
                match ds {
                    Some(DirectSelect::ReadImmStatus) if ours => {
                        card.say(format!("BUS| step {step} direct select ReadImmStatus to card {}: the 2507's bus adapter, immediate status 0140", crate::mfiop::MFIOP_CARD));
                        (None, vec![(0x38, crate::mfiop::IMMEDIATE_STATUS.to_vec())])
                    }
                    Some(DirectSelect::ReadImmStatus) => {
                        card.say(format!("BUS| step {step} direct select ReadImmStatus to card mask {mask:04x}: no card, status {:02x}", crate::mfiop::EMPTY_SLOT_STATUS));
                        (Some(crate::mfiop::EMPTY_SLOT_STATUS), vec![(0x30, vec![0; 4]), (0x3E, vec![crate::mfiop::EMPTY_SLOT_IMMEDIATE])])
                    }
                    Some(DirectSelect::UnitReset) if ours => {
                        not_yet(card, &format!("a direct select UnitReset ({port:02X}) to the running card"));
                        (None, Vec::new())
                    }
                    _ => {
                        card.say(format!("BUS| step {step} direct select {name} ({port:#04x}) to card mask {mask:04x}{}: acknowledged, nothing answered", if ours { " (the 2507's position)" } else { "" }));
                        (None, Vec::new())
                    }
                }
            }
        }
    }

    /// Whether the system issues its requests in the synchronous form (`0D r,8`): an IPL from
    /// the disk.
    pub fn synchronous_requests(&self) -> bool {
        match self {
            ServiceSide::StandIn { mfiop, .. } => mfiop.from_disk(),
            // every request reaches the card's role (which stops), in either form
            ServiceSide::Own(_) => true,
        }
    }

    /// An IPCF request to bus unit 1: its end and the steps to it, or none yet.  On the card
    /// the request goes to its code ([`ServiceSide::card`], [`Card2507::request`]): the bus
    /// carries it there before it asks this.
    pub fn request(&mut self, va: VirtualAddress, io: &mut dyn BusIo) -> Result<Option<(Inbound, u64)>, String> {
        match self {
            ServiceSide::StandIn { mfiop, .. } => mfiop.request(va, io),
            ServiceSide::Own(_) => Err(format!("an IPCF request to the card as I/O processor (block {va}) not taken by its transport")),
        }
    }

    /// The card, when the side is the B10's 2507 on its own code.
    /// The 2507 taken out of the bus, to outlive this IPL (an empty card left in its place, the
    /// bus going with the IPL); `None` on the stand-ins.
    pub fn take_card(&mut self) -> Option<Box<Card2507>> {
        match self {
            ServiceSide::StandIn { .. } => None,
            ServiceSide::Own(card) => {
                let empty = Card2507::new(None).ok()?;
                Some(Box::new(std::mem::replace(&mut **card, empty)))
            }
        }
    }

    pub fn card(&mut self) -> Option<&mut Card2507> {
        match self {
            ServiceSide::StandIn { .. } => None,
            ServiceSide::Own(card) => Some(card),
        }
    }

    /// An answer given otherwise than the RISC IOP's, counted.
    pub fn note(&mut self, t: Translation) {
        match self {
            ServiceSide::StandIn { mfiop, .. } => mfiop.note(t),
            ServiceSide::Own(_) => {}
        }
    }

    /// OS/400 V1's forms on bus unit 1: request messages read whole, a display station's VPD
    /// record with its key and keyboard identification, the disks as V1 knows them, the tape as
    /// a 6346 naming its microcode loads.
    pub fn declare_v1(&mut self) {
        match self {
            ServiceSide::StandIn { mfiop, .. } => {
                mfiop.contiguous_requests = true;
                mfiop.station_keyboard_vpd = true;
                // each disk as itself where V1R1 knows its type (6100-015, 9335-B01), else as a
                // 9335-B01, with its class's microcode loads
                mfiop.declare_v1_disks();
                // a stand-in: the catalog's tape units are later ones than V1R1 knows
                mfiop.answer_tape_as(&crate::mfiop::Part::new("6346", "001"));
                // the class 3 loads for the tape: 82700381 the controller, 82700301 the unit
                mfiop.name_tape_microcode(0x8270_0381, 0x8270_0301);
            }
            // the stand-in's V1 forms are its own answers: the card's code gives its own
            ServiceSide::Own(_) => {}
        }
    }

    /// The requests answered, by route and request code.
    pub fn served(&self) -> &BTreeMap<(Option<Route>, u16), u64> {
        match self {
            ServiceSide::StandIn { mfiop, .. } => &mfiop.served,
            ServiceSide::Own(_) => &NONE_SERVED,
        }
    }

    /// The answers given otherwise than the RISC IOP's, counted.
    pub fn translated(&self) -> &BTreeMap<Translation, u64> {
        match self {
            ServiceSide::StandIn { mfiop, .. } => &mfiop.translated,
            ServiceSide::Own(_) => &NONE_TRANSLATED,
        }
    }
}

/// The media and the disks.
impl ServiceSide {
    /// The operator changes the tape unit's cartridge (`None` unloads).
    pub fn mount_tape(&mut self, path: Option<&Path>) -> Result<(), String> {
        match self {
            ServiceSide::StandIn { mfiop, .. } => mfiop.mount_tape(path),
            ServiceSide::Own(card) => {
                let loaded = path.map(crate::mfiop_2507::tape_file).transpose()?;
                card.change_cartridge(loaded).map(|_| ()).map_err(|e| e.to_string())
            }
        }
    }

    /// The IPL type the card's own control panel holds (0-3 for A-D), when the 2507 runs its
    /// own code.
    pub fn own_panel_type(&self) -> Option<u8> {
        match self {
            ServiceSide::StandIn { .. } => None,
            ServiceSide::Own(card) => Some(card.held_ipl_type()),
        }
    }

    /// The own-code card's panel's battery-backed bytes (`None`: the stand-in).
    pub fn own_panel_memory(&self) -> Option<[u8; 2]> {
        match self {
            ServiceSide::StandIn { .. } => None,
            ServiceSide::Own(card) => Some(card.panel_memory()),
        }
    }

    /// What the card's own control panel shows (its sixteen characters), when the 2507 runs
    /// its own code.
    pub fn own_panel_display(&self) -> Option<String> {
        match self {
            ServiceSide::StandIn { .. } => None,
            ServiceSide::Own(card) => Some(card.display()),
        }
    }

    /// The tape unit's state, for the trace and the operator.
    pub fn tape_state(&self) -> Option<String> {
        match self {
            ServiceSide::StandIn { mfiop, .. } => mfiop.tape_state(),
            ServiceSide::Own(card) => card.tape_state(),
        }
    }

    /// Each disk unit.
    pub fn for_each_disk(&mut self, f: &mut dyn FnMut(&mut dyn solstice_devices::DiskUnit)) {
        match self {
            ServiceSide::StandIn { mfiop, .. } => mfiop.for_each_disk(f),
            // the card's disks are its targets' images, not the machine's disk units
            ServiceSide::Own(_) => {}
        }
    }

    /// What the disks and the tape moved (as [`Mfiop::storage_activity`]).
    pub fn storage_activity(&self) -> (solstice_machine::machine::StorageActivity, (u64, u64), &[u64]) {
        match self {
            ServiceSide::StandIn { mfiop, .. } => mfiop.storage_activity(),
            ServiceSide::Own(card) => card.storage_activity(),
        }
    }

    /// Release the host files (the disk images and their locks, the cartridge).
    pub fn detach(&mut self) -> Vec<String> {
        match self {
            ServiceSide::StandIn { mfiop, .. } => mfiop.detach(),
            // the card keeps its images: it outlives the IPL
            ServiceSide::Own(_) => Vec::new(),
        }
    }
}
