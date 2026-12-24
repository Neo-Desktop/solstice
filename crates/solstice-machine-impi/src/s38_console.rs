//! The System/38 machine console as a device (OU 02, its partner port OU 03): the 16 x 64
//! display buffer, the cursor, the keyboard and the one outstanding read, as the console's
//! commands use them, and the 5250 picture of that buffer the system shows to a TN5250 client.
//!
//! **Sources.**  The buffer, the write stream's orders and the attribute byte are GA21-9331-01
//! ch.23's; the commands, their command/response bytes and the read data's layout are what
//! SM1's console IOM sends and expects, and each command's behaviour is the reading that use
//! suggests.  What this file adds says so where it is: the repeat-to-address order's end, a
//! cancelled read's byte F, a command it does not know (command reject), and every choice of
//! the 24 x 80 picture.
//!
//! **Sharing.**  [`DisplayScreen`] (the `Screen` the console unit runs in the processor's
//! channel) and the system (the operator's TN5250 client) share one [`ConsoleDevice`] behind
//! a mutex: the screen applies the program's commands, the system shows the buffer and hands
//! in the operator's keys; [`ConsoleDevice::take_event`] tells the system when a pending read
//! ended, for `SysImpi::channel_event`.
//!
//! **The native console protocol.**  Besides the 5250 picture, the device can keep what its
//! commands did as the console's own records ([`native`]), for a client that takes the
//! console's data stream itself (the system's `S38-CONSOLE` terminal type): each write with its
//! command/response bytes, each Read Modified begun and how it ended, the whole buffer.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use solstice_cpu_impi::system::{Bstat, ChannelIo, ChannelStop, FobEnd};

use crate::s38::{FobData, Screen};

/// The buffer: 16 rows of 64 positions (GA21-9331-01 p.23-5).
pub const ROWS: usize = 16;
pub const COLS: usize = 64;
const SIZE: usize = ROWS * COLS;

/// The console's commands (FOB +9).
pub const WRITE: u8 = 0x01;
pub const READ_MODIFIED: u8 = 0x12;
pub const READ_BUFFER: u8 = 0x22;
pub const SENSE: u8 = 0x0A;
pub const CANCEL: u8 = 0x4C;

/// An attribute byte's bits (GA21-9331-01 Fig. 23-2): X'20'-X'3F'.
const ATTR_UNDERLINE: u8 = 0x10;
const ATTR_MDT: u8 = 0x08;
const ATTR_PROTECTED: u8 = 0x04;
const ATTR_NONDISPLAY: u8 = 0x02;
/// Bit 7, "reserved (binary 0)" in GA21-9331-01 Fig. 23-2.  The S/38 console has no
/// high-intensity attribute.  **Emulator extension** (chosen here, not S/38 behaviour): when a
/// write asks for it with [`EXT_BRIGHT`], this bit shows as 5250 high intensity in the picture;
/// otherwise it is ignored, as the hardware would.
const ATTR_BRIGHT: u8 = 0x01;

/// **Emulator extension**: X'80' in a Write's first control byte (FOB command/response byte A)
/// turns on [`ATTR_BRIGHT`] for that write's picture.  GA21-9331-01 p.23-3 defines that byte's
/// bits 0-4 as "Reserved (binary 0)", so no correct S/38 program -- SM1 sends 00 -- sets it; a
/// toy program may, for a bright title.
pub const EXT_BRIGHT: u8 = 0x80;

fn is_attribute(b: u8) -> bool {
    (0x20..=0x3F).contains(&b)
}

/// What the operator typed into a field: the buffer address of its first data position, and
/// the data.
pub type Typed = (usize, Vec<u8>);

/// An AID key the operator pressed, with the cursor where it was (zero-based, in the buffer).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Key {
    pub aid: u8,
    pub row: u8,
    pub col: u8,
}

/// The console's state.
#[derive(Clone, Debug)]
pub struct ConsoleDevice {
    pub buffer: [u8; SIZE],
    /// The cursor, a buffer address.
    pub cursor: usize,
    pub keyboard_locked: bool,
    /// A Read Modified is outstanding.
    pub read_pending: bool,
    /// The outstanding read was cancelled (OU 03's 4C): it ends with no data.
    cancelled: bool,
    /// Keys the operator pressed and no read has taken yet.
    pub keys: VecDeque<Key>,
    /// The buffer, the cursor or the keyboard changed since the system last showed it.
    pub changed: bool,
    /// A pending read can end now: the system tells the processor.
    event: bool,
    /// Writes taken, for the system's notes.
    pub writes: u64,
    /// The last write asked for the bright extension ([`EXT_BRIGHT`]).
    pub bright: bool,
    /// The operator pressed System Request: an attention the channel reports (SM1's channel
    /// poll, OU X'00' command 22), taken by [`ConsoleDevice::take_attention`].
    pub attention: bool,
    /// The audible alarm is on, as a write's control value last set it ([`ConsoleDevice::indicators`]).
    pub alarm: bool,
    /// The Attention indicator is lit, as a write's control value last set it: "a message for
    /// you" (SC21-7735-03 p.2-3).  Not [`ConsoleDevice::attention`], the channel's.
    pub attention_light: bool,
    /// The outstanding read is the IOM's System Request read (a Read Modified that leaves the
    /// keyboard locked), issued at this time of day (the guest's, TOD units) and not yet given
    /// its device end ([`ConsoleDevice::SYSREQ_READ_END`], [`ConsoleDevice::due`]).
    sysreq_read: Option<u64>,
    /// The outstanding read has had the device end [`ConsoleDevice::give_way`] gives it.
    gave_way: bool,
    /// The native records ([`native`]) not yet taken, kept only once the system asks
    /// ([`ConsoleDevice::keep_native`]): `None`, none are kept.
    native: Option<Vec<Vec<u8>>>,
}

impl Default for ConsoleDevice {
    fn default() -> Self {
        ConsoleDevice { buffer: [0x40; SIZE], cursor: 0, keyboard_locked: true, read_pending: false, cancelled: false, keys: VecDeque::new(), changed: false, event: false, writes: 0, bright: false, alarm: false, attention_light: false, attention: false, sysreq_read: None, gave_way: false, native: None }
    }
}

impl ConsoleDevice {
    /// The device's state: the buffer, the cursor, the keyboard, the outstanding read (and
    /// whether it has given way), the keys no read has taken, the alarm and the Attention light.
    pub fn save_state(&self, w: &mut solstice_formats::state::Writer) {
        w.bytes(&self.buffer);
        w.put(&self.cursor);
        w.put(&self.keyboard_locked);
        w.put(&self.read_pending);
        w.put(&self.cancelled);
        w.count(self.keys.len());
        for k in &self.keys {
            w.put(&(k.aid, k.row, k.col));
        }
        w.put(&self.changed);
        w.put(&self.event);
        w.put(&self.writes);
        w.put(&self.bright);
        w.put(&self.attention);
        w.put(&self.sysreq_read);
        w.put(&self.gave_way);
        w.put(&self.alarm);
        w.put(&self.attention_light);
    }

    /// The state [`ConsoleDevice::save_state`] wrote.
    pub fn load_state(&mut self, r: &mut solstice_formats::state::Reader) -> Result<(), solstice_formats::state::StateError> {
        let buffer = r.bytes()?;
        self.buffer = buffer.try_into().map_err(|_| r.error(&format!("the console's buffer is {} bytes, not {SIZE}", buffer.len())))?;
        self.cursor = r.get()?;
        if self.cursor >= SIZE {
            return Err(r.error("the console's cursor is past its buffer"));
        }
        self.keyboard_locked = r.get()?;
        self.read_pending = r.get()?;
        self.cancelled = r.get()?;
        let n = r.count()?;
        self.keys = VecDeque::with_capacity(n);
        for _ in 0..n {
            let (aid, row, col) = r.get()?;
            self.keys.push_back(Key { aid, row, col });
        }
        self.changed = r.get()?;
        self.event = r.get()?;
        self.writes = r.get()?;
        self.bright = r.get()?;
        self.attention = r.get()?;
        self.sysreq_read = r.get()?;
        self.gave_way = r.get()?;
        self.alarm = r.get()?;
        self.attention_light = r.get()?;
        Ok(())
    }

    /// A shared device.
    pub fn shared() -> Arc<Mutex<ConsoleDevice>> {
        Arc::new(Mutex::new(ConsoleDevice::default()))
    }

    /// Apply a Write's control value byte 0 (`+A`: X'04' erase screen, X'02' erase unprotected,
    /// X'01' reset MDTs; GA21-9331-01 p.23-2's bits, matched to SM1's use) and its stream
    /// (GA21-9331-01 ch.23: X'11' row col SBA, X'13' IC at the current address, X'02' row col
    /// char repeat to address, other bytes into the buffer).  A row or column past the 16 x 64
    /// buffer is not one of the four stream errors (GA21-9331-01 p.23-7): the buffer address
    /// wraps, row x 64 + col modulo 1024 (the reading chosen here of the manual's "automatic
    /// address wrap around").  SM1's console IOM sends SBA `FF 00` as the cursor of an input
    /// panel without an input field, which so lands on row 15 col 0.
    /// System Request (GA21-9331-01 p.23-4: the one key a locked keyboard still takes): an
    /// attention for the channel to report (chosen here); the system raises the channel event.
    pub fn sys_req(&mut self) {
        self.attention = true;
        self.event = true;
    }

    /// From now on keep the native records ([`native`]) for [`ConsoleDevice::take_native`].
    pub fn keep_native(&mut self) {
        self.native.get_or_insert_with(Vec::new);
    }

    /// The native records kept since the last take, in order.
    pub fn take_native(&mut self) -> Vec<Vec<u8>> {
        self.native.as_mut().map(std::mem::take).unwrap_or_default()
    }

    fn note(&mut self, record: Vec<u8>) {
        if let Some(n) = &mut self.native {
            n.push(record);
        }
    }

    /// The console as [`native::SCREEN`] gives it: the whole state, what a client loads.
    pub fn native_screen(&self) -> Vec<u8> {
        let mut flags = 0;
        if self.read_pending {
            flags |= native::FLAG_READ;
        }
        if self.keyboard_locked {
            flags |= native::FLAG_LOCKED;
        }
        if self.alarm {
            flags |= native::FLAG_ALARM;
        }
        if self.attention_light {
            flags |= native::FLAG_ATTENTION;
        }
        let mut out = vec![native::SCREEN, native::VERSION, ROWS as u8, COLS as u8, (self.cursor / COLS) as u8, (self.cursor % COLS) as u8, flags];
        out.extend_from_slice(&self.buffer);
        out
    }

    /// A System Request not yet reported, taken.
    pub fn take_attention(&mut self) -> bool {
        std::mem::take(&mut self.attention)
    }

    pub fn write(&mut self, cv0: u8, stream: &[u8]) {
        self.bright = cv0 & EXT_BRIGHT != 0;
        if cv0 & 0x04 != 0 {
            self.buffer = [0x40; SIZE];
        }
        if cv0 & 0x02 != 0 {
            self.erase_unprotected();
        }
        if cv0 & 0x01 != 0 {
            self.buffer.iter_mut().filter(|b| is_attribute(**b)).for_each(|b| *b &= !ATTR_MDT);
        }
        let addr = |r: u8, c: u8| (r as usize * COLS + c as usize) % SIZE;
        let (mut at, mut i) = (0usize, 0usize);
        while i < stream.len() {
            match stream[i] {
                0x11 if i + 2 < stream.len() => {
                    at = addr(stream[i + 1], stream[i + 2]);
                    i += 3;
                }
                0x13 => {
                    self.cursor = at;
                    i += 1;
                }
                0x02 if i + 3 < stream.len() => {
                    // repeat through address: "propagated from the current buffer location up
                    // to, and including, the target address location" (GA21-9331-01 p.23-6);
                    // the address then stands past the target
                    let to = addr(stream[i + 1], stream[i + 2]);
                    let c = stream[i + 3];
                    loop {
                        self.buffer[at] = c;
                        let done = at == to;
                        at = (at + 1) % SIZE;
                        if done {
                            break;
                        }
                    }
                    i += 4;
                }
                b => {
                    self.buffer[at] = b;
                    at = (at + 1) % SIZE;
                    i += 1;
                }
            }
        }
        self.writes += 1;
        self.changed = true;
    }

    fn erase_unprotected(&mut self) {
        let mut unprotected = false;
        for b in self.buffer.iter_mut() {
            if is_attribute(*b) {
                unprotected = *b & 0x04 == 0;
            } else if unprotected {
                *b = 0x40;
            }
        }
    }

    /// A Write's control value byte 1 (`+B`), its alarm and Attention light fields, performed
    /// after the write (GA21-9800-1 p.22, the console's Request I/O: "the audible alarm at the
    /// console can be turned on or off by setting the alarm field ... the attention indicator
    /// light on the console is controlled in a similar manner").  Each is two bits, as the
    /// keyboard's are: bits 12-13 the alarm (X'08' on, X'04' or both off), bits 14-15 the
    /// Attention light (X'02' on, X'01' or both off), neither bit unchanged.  CPF's writes use
    /// them so: a break message's display X'18' (unlock, alarm on), an inquiry's X'22' (lock,
    /// Attention on), an ordinary display X'14' or X'24' (alarm off), X'21' (Attention off).
    ///
    /// The device keeps the two states and sounds nothing itself: what an alarm that is on
    /// sounds like is its client's.  On the real console, with the alarm feature, "the alarm
    /// sounds until you reply to the message or otherwise indicate a response", where a 5251's
    /// "only buzzes briefly" (SC21-7735-03 p.11-8); the Attention indicator of a queue in
    /// notify mode lights and sounds nothing.  The 5250 picture
    /// ([`ConsoleDevice::to_5250`]) shows neither.
    pub fn indicators(&mut self, cv1: u8) {
        let field = |on: u8, off: u8, was: bool| match (cv1 & on != 0, cv1 & off != 0) {
            (false, false) => was,
            (true, false) => true,
            _ => false,
        };
        let (alarm, light) = (field(0x08, 0x04, self.alarm), field(0x02, 0x01, self.attention_light));
        if (alarm, light) != (self.alarm, self.attention_light) {
            self.alarm = alarm;
            self.attention_light = light;
            self.changed = true;
        }
    }

    /// Control value byte 1 (`+B`, after the command), its keyboard field: X'20'/X'10' lock/unlock
    /// (as SM1 uses them).  A Write's alarm and Attention light fields are
    /// [`ConsoleDevice::indicators`]'.
    ///
    /// An unlock loses a key the keyboard took with no read out ([`ConsoleDevice::key`]): "a
    /// keyboard unlock causes the function key identity to be lost" (GA21-9331-01 p.23-4).  The
    /// data it keyed stays in the buffer.  A Read Modified takes such a key before its own
    /// control value is looked at, so the read that follows the key still ends with it.
    pub fn keyboard(&mut self, cv1: u8) {
        if cv1 & 0x20 != 0 {
            self.keyboard_locked = true;
            self.changed = true;
        }
        if cv1 & 0x10 != 0 {
            self.keyboard_locked = false;
            self.keys.clear();
            self.changed = true;
        }
    }

    /// A Cancel command completed: "completion of a Cancel command causes the keyboard to be
    /// locked" (GA21-9331-01 p.23-4), whether or not a read was out for it to cancel.  A read
    /// that was out ends with no data ([`DisplayScreen::poll`]).  Until a later command unlocks
    /// the keyboard the console takes no key, so none falls between the cancelled read and the
    /// next one.
    pub fn cancel(&mut self) {
        if self.read_pending {
            self.cancelled = true;
            self.event = true;
        } else if !self.keyboard_locked {
            // no read's end tells a native client: it is sent the keyboard with the screen
            let screen = {
                self.keyboard_locked = true;
                self.native_screen()
            };
            self.note(screen);
        }
        self.keyboard_locked = true;
        self.changed = true;
    }

    /// The operator pressed an AID key with the cursor at (`row`, `col`), having typed
    /// `fields` (each: the buffer address of its first data position and the data): the data
    /// goes into the buffer with the field's MDT on, the key is queued for the read, and a
    /// pending read can end (the keyboard locks, as a display's does after an AID).  With the
    /// keyboard unlocked and no read out the key is taken the same way, and the next Read
    /// Modified ends with it at once (GA21-9331-01 p.23-4).
    ///
    /// A locked keyboard takes no key (`false`, nothing changed but [`ConsoleDevice::changed`]).
    /// The operator at the console cannot key one.  A client can send one it keyed before it was
    /// shown the keyboard locked (a read cancelled meanwhile): the data it typed is not the
    /// buffer's, and it is shown the buffer again.
    #[must_use]
    pub fn key(&mut self, key: Key, fields: &[Typed]) -> bool {
        if self.keyboard_locked {
            self.changed = true;
            return false;
        }
        for (at, data) in fields {
            if let Some(a) = (0..*at).rev().find(|&p| is_attribute(self.buffer[p])) {
                self.buffer[a] |= ATTR_MDT;
            }
            for (k, b) in data.iter().enumerate() {
                let p = (at + k) % SIZE;
                if is_attribute(self.buffer[p]) {
                    break;
                }
                // a keyboard enters characters: a null or control byte from the client (a 5250
                // client may send nulls for positions not typed) is taken as a blank
                self.buffer[p] = if *b < 0x40 { 0x40 } else { *b };
            }
        }
        self.keys.push_back(key);
        self.keyboard_locked = true;
        self.changed = true;
        if self.read_pending {
            self.event = true;
        }
        true
    }

    /// Whether `fields` could have been typed on the display as it is: each begins an input
    /// field.  A TN5250 client keys on its own copy of the display and sends a whole record: one
    /// that crossed the next display on its way was typed on the one before, and its text would
    /// be this one's.  A record with no field (a bare Enter) does not tell.
    pub fn typed_here(&self, fields: &[Typed]) -> bool {
        fields.iter().all(|(at, _)| at.checked_sub(1).and_then(|a| self.buffer.get(a)).is_some_and(|&b| is_attribute(b) && b & ATTR_PROTECTED == 0))
    }

    /// How long the IOM's System Request read stays out before the console presents device
    /// end.  The VMC's console IOM issues that read (keyboard locked, no data area) when it
    /// varies the console on and on its 2-second timer, and takes nothing but completions and
    /// attentions until the read ends (search key X'88000000').  A device end attention ends
    /// it: the IOM cancels the read, serves its queue (CPF's activate, its writes) and goes on,
    /// with no System Request event (as it does for the operator's key, which this channel
    /// reports the same way).  The 2 seconds are chosen here to match that timer; without an
    /// end CPF's console session waits for the operator and CPF ends the IPL with 09BC "the
    /// system console is locked".  A stand-in, not a device behaviour, and not SC21-9037-03
    /// p.7-44's FOB time-out either: the VMC's own FOB time-out task (SMFOBT) does time the
    /// read out once it has been out past the QCT's limit, and the VMC then logs the error and
    /// ends the IPL with 0821.  Whatever ends it on the machine comes before that limit.
    ///
    /// The 2 seconds are the guest's (its time of day, [`ChannelIo::tod`]), so the end keeps
    /// its place among the VMC's own timers under either clock: under `[clock] source =
    /// instructions` the wait state carries the time of day far ahead of the wall, and an end
    /// timed by the wall came after SMFOBT's time-out, at step 16,638,237 of an IPL from disk.
    pub const SYSREQ_READ_END: u64 = 2 * solstice_cpu_impi::system::TOD_HZ;

    /// The machine's time is `now` (TOD units): a System Request read out
    /// [`ConsoleDevice::SYSREQ_READ_END`] since it was issued is owed its device end, which
    /// [`ConsoleDevice::take_event`] then reports.  `Some(time out)`: the read just ended, out
    /// that many TOD units.
    pub fn due(&mut self, now: u64) -> Option<u64> {
        let since = now.saturating_sub(self.sysreq_read?);
        if !self.read_pending || since < Self::SYSREQ_READ_END {
            return None;
        }
        self.sysreq_read = None;
        self.attention = true;
        self.event = true;
        self.note(vec![native::READ_END, native::BY_DEVICE_END]);
        Some(since)
    }

    /// The operator's read (the keyboard open) is out and the system has work waiting behind it
    /// (on the console OU task's queues, [`solstice_cpu_impi::system::SysImpi::ou_work_behind`]):
    /// the read gets its device end, once, as the System Request read does at
    /// [`ConsoleDevice::SYSREQ_READ_END`].  The IOM cancels the read, serves what waits and
    /// reads again.  At a PWRDWNSYS the TERMINATION DISPLAY's read is out while CPF's requests
    /// (key X'C8') wait on the IOM's queue, which takes only the read's end (key X'88'); held
    /// for a key, the console job never ended, the power down's time limit ran out and the VMC
    /// ended in TI 0821.  A display with nothing waiting behind it (DSPSYSVAL's) keeps its read
    /// for the operator.  What does this on the machine is not known: a stand-in, as the
    /// System Request read's end is.  Whether it gave way.
    pub fn give_way(&mut self) -> bool {
        if !self.read_pending || self.keyboard_locked || self.gave_way {
            return false;
        }
        self.gave_way = true;
        self.attention = true;
        self.event = true;
        true
    }

    /// Whether a pending read can end now, or the console owes the channel an attention
    /// (taken: the system says so once).
    pub fn take_event(&mut self) -> bool {
        std::mem::take(&mut self.event)
    }

    /// A Read Modified's data for `key`: AID, cursor row and column, then `11 rr cc` and
    /// the data of every field whose attribute has the MDT on.  The console client's reply is
    /// this too, made from its own copy of the device.
    pub fn read_modified_data(&self, key: Key) -> Vec<u8> {
        let mut out = vec![key.aid, key.row, key.col];
        // Help and Sys Req bring no field data (3 bytes only)
        if matches!(key.aid, 0xF3 | 0xFC) {
            return out;
        }
        for p in 0..SIZE {
            let a = self.buffer[p];
            if !is_attribute(a) || a & ATTR_MDT == 0 {
                continue;
            }
            let first = (p + 1) % SIZE;
            out.extend_from_slice(&[0x11, (first / COLS) as u8, (first % COLS) as u8]);
            let mut q = first;
            while !is_attribute(self.buffer[q]) && q != p {
                out.push(self.buffer[q]);
                q = (q + 1) % SIZE;
            }
        }
        out
    }

    /// Read Buffer's data: cursor (2), keyboard status (1), the 1024 positions.  The status is
    /// the keyboard, the alarm and the Attention light, each on or off in the two bits a
    /// Write's control value sets it by, so that it "can be used directly in the second byte of
    /// the control value" (GA21-9800-1 p.24).
    fn read_buffer_data(&self) -> Vec<u8> {
        let status = (if self.keyboard_locked { 0x20 } else { 0x10 }) | (if self.alarm { 0x08 } else { 0x04 }) | (if self.attention_light { 0x02 } else { 0x01 });
        let mut out = vec![(self.cursor / COLS) as u8, (self.cursor % COLS) as u8, status];
        out.extend_from_slice(&self.buffer);
        out
    }

    /// The 5250 Write To Display that shows the buffer on a 24 x 80 station: Clear Unit, a
    /// write (keyboard unlocked while a read is outstanding and the device's keyboard is), each
    /// of the 16 rows at screen row `top + r`, column `left` (one-based), the cursor, and a Read
    /// MDT Fields while a read is outstanding.  The S/38's attribute bytes become 5250
    /// attributes in their position (SA21-9247-06's attribute table: nondisplay X'27',
    /// underscore X'24', high intensity X'22', both X'26', else normal X'20'; high intensity
    /// for the reserved bit X'01' only under the emulator extension [`EXT_BRIGHT`]); an
    /// UNPROTECTED one (bit X'04' off: an input field, SM1's X'30') becomes a 5250 Start Field
    /// at that position (SA21-9247: `1D FFW attribute length`, FFW X'4000' an input field, X'08'
    /// in its second byte when the S/38 attribute's MDT is on), its length the positions to the
    /// next attribute or the row's end, its data the buffer's, so the operator types into it
    /// and a Read MDT Fields brings it back.  Other bytes below X'40' show blank.  A field is
    /// cut at the buffer row's edge (the rows are not adjacent on the 24 x 80 screen).  All of
    /// this picture is chosen here: the S/38 console's own display is not modelled.
    ///
    /// The picture shows nothing of the console's Attention indicator or its alarm
    /// ([`ConsoleDevice::indicators`]): a 5250 station's message waiting indicator and its alarm
    /// are left as they are.  A native client has both.
    pub fn to_5250(&self, top: u8, left: u8) -> Vec<u8> {
        let open = self.read_pending && !self.keyboard_locked;
        let mut ds = vec![0x04, 0x40, 0x04, 0x11, 0x00, if open { 0x08 } else { 0x00 }];
        let shown = |b: u8| -> u8 {
            if is_attribute(b) {
                if b & ATTR_NONDISPLAY != 0 {
                    0x27
                } else {
                    0x20 | if b & ATTR_UNDERLINE != 0 { 0x04 } else { 0 } | if self.bright && b & ATTR_BRIGHT != 0 { 0x02 } else { 0 }
                }
            } else if b < 0x40 {
                0x40
            } else {
                b
            }
        };
        for r in 0..ROWS {
            ds.extend_from_slice(&[0x11, top + r as u8, left]);
            let row = &self.buffer[r * COLS..(r + 1) * COLS];
            for (c, &b) in row.iter().enumerate() {
                if is_attribute(b) && b & ATTR_PROTECTED == 0 {
                    let len = row[c + 1..].iter().position(|&x| is_attribute(x)).unwrap_or(COLS - c - 1);
                    let mdt = if b & ATTR_MDT != 0 { 0x08 } else { 0x00 };
                    ds.extend_from_slice(&[0x1D, 0x40, mdt, shown(b), 0x00, len as u8]);
                } else {
                    ds.push(shown(b));
                }
            }
            // a normal attribute after the row: the field ends at the buffer's edge on screen
            ds.push(0x20);
        }
        let (cr, cc) = ((self.cursor / COLS) as u8, (self.cursor % COLS) as u8);
        ds.extend_from_slice(&[0x13, top + cr, left + cc]);
        if open {
            ds.extend_from_slice(&[0x04, 0x52, 0x00, 0x00]);
        }
        ds
    }

    /// The buffer as 16 lines of text (EBCDIC cp037; attributes and controls as blanks).
    pub fn text(&self) -> Vec<String> {
        self.buffer
            .chunks(COLS)
            .map(|row| row.iter().map(|&b| if b < 0x40 { ' ' } else { solstice_formats::ebcdic::cp037_char(b) }).collect())
            .collect()
    }
}

/// The console's commands applied to a shared [`ConsoleDevice`].
pub struct DisplayScreen {
    pub device: Arc<Mutex<ConsoleDevice>>,
}

impl DisplayScreen {
    fn device(&self) -> std::sync::MutexGuard<'_, ConsoleDevice> {
        self.device.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// A Read Modified ends: its data at the FOB's data address, the byte count in FOB +E..F
    /// BSTAT command complete; the keyboard as +B says.  Device end follows, an attention the
    /// channel reports after the read's completion: the VMC's console IOM, given a read that an
    /// AID key ended while the console is held for it, waits for exactly that attention (after
    /// the read ORE completes, a receive keyed X'84060000' -- the key the channel handler gives
    /// an OU X'02' attention with F X'02') before it releases the console and answers CPF's
    /// request.  Without it the answer waits for CPF's next request or the operator's System
    /// Request; that the hardware raises it is the reading that code suggests.
    ///
    /// A data address the channel cannot reach (a page not in main store) is the OU task's
    /// exception, as for every unit: the read is left as it was, its key first in line, for the
    /// FOB's retry once the page is in.
    fn end_read(&self, fob: &FobData, key: Key, io: &mut dyn ChannelIo) -> Result<Bstat, ChannelStop> {
        let data = self.device().read_modified_data(key);
        if let Err(e) = io.write(fob.address, &data).and_then(|()| io.write(fob.at + 0xE, &(data.len() as u16).to_be_bytes())) {
            let mut d = self.device();
            d.keys.push_front(key);
            d.read_pending = true;
            return Err(e);
        }
        {
            let mut d = self.device();
            d.sysreq_read = None;
            d.attention = true;
            d.event = true;
            d.note(vec![native::READ_END, native::BY_KEY]);
        }
        if io.tracing() {
            io.trace(&format!("CONSOLE OU 02 Read Modified ends: AID {:02X} cursor {:02X},{:02X}, {} bytes", key.aid, key.row, key.col, data.len()));
        }
        Ok(Bstat::COMPLETE)
    }
}

impl Screen for DisplayScreen {
    fn take_event(&mut self) -> bool {
        self.device().take_event()
    }

    fn fob(&mut self, fob: &FobData, io: &mut dyn ChannelIo) -> Result<FobEnd, ChannelStop> {
        let cr = fob.command_response;
        match (fob.ou, fob.command) {
            (_, WRITE) => {
                {
                    let mut d = self.device();
                    d.write(cr[0], &fob.bytes);
                    d.keyboard(cr[1]);
                    d.indicators(cr[1]);
                    let mut rec = vec![native::WRITE];
                    rec.extend_from_slice(&cr);
                    rec.extend_from_slice(&fob.bytes);
                    d.note(rec);
                }
                if io.tracing() {
                    io.trace(&format!("CONSOLE OU 02 Write: {} bytes, control {:02X} {:02X}", fob.bytes.len(), cr[0], cr[1]));
                    let rows = self.device().text();
                    for (n, row) in rows.iter().enumerate().filter(|(_, r)| !r.trim().is_empty()) {
                        io.trace(&format!("CONSOLE   row {n:2}: {}", row.trim_end()));
                    }
                }
                Ok(FobEnd::Complete(Bstat::COMPLETE))
            }
            (_, READ_MODIFIED) => {
                let key = {
                    let mut d = self.device();
                    // a key taken with no read out ends this read at once, the keyboard left
                    // locked as the key locked it; the read's control value is for a read that waits
                    let key = d.keys.pop_front();
                    if key.is_none() {
                        d.keyboard(cr[1]);
                    }
                    d.read_pending = true;
                    d.cancelled = false;
                    d.changed = true;
                    // the keyboard stays locked: the IOM's System Request read
                    // (ConsoleDevice::SYSREQ_READ_END); an operator's read unlocks it (X'30')
                    d.sysreq_read = d.keyboard_locked.then(|| io.time());
                    d.gave_way = false;
                    let mut rec = vec![native::READ];
                    rec.extend_from_slice(&cr);
                    d.note(rec);
                    key
                };
                match key {
                    Some(k) => {
                        self.device().read_pending = false;
                        Ok(FobEnd::Complete(self.end_read(fob, k, io)?))
                    }
                    None => Ok(FobEnd::Pending),
                }
            }
            (_, READ_BUFFER) => {
                let data = self.device().read_buffer_data();
                io.write(fob.address, &data)?;
                io.write(fob.at + 0xE, &(data.len() as u16).to_be_bytes())?;
                Ok(FobEnd::Complete(Bstat::COMPLETE))
            }
            (_, SENSE) => {
                // eight bytes of device status, content unknown: zeros
                io.write(fob.address, &[0; 8])?;
                Ok(FobEnd::Complete(Bstat::COMPLETE))
            }
            (crate::s38::CONSOLE_PARTNER_OU, CANCEL) => {
                self.device().cancel();
                Ok(FobEnd::Complete(Bstat::COMPLETE))
            }
            // a command the console does not take: command reject (BSTAT byte E bit 5, SC21
            // p.7-13; chosen as the adapter's answer)
            _ => Ok(FobEnd::Complete(Bstat::REJECT)),
        }
    }

    fn poll(&mut self, fob: &FobData, io: &mut dyn ChannelIo) -> Result<Option<Bstat>, ChannelStop> {
        let key = {
            let mut d = self.device();
            if !d.read_pending {
                return Ok(None);
            }
            if d.cancelled {
                // a cancelled read: command complete with byte F non-zero, "no data" (SM1
                // needs only byte F non-zero; X'01' is chosen here)
                d.cancelled = false;
                d.read_pending = false;
                d.note(vec![native::READ_END, native::BY_CANCEL]);
                // device end follows the cancelled read as it follows one an AID key ends
                // (end_read): SM1's console IOM cancels its read to write a progress line and
                // waits, once it has read again, for the X'84' notice before it serves the next
                // request (the reading chosen here)
                d.attention = true;
                d.event = true;
                return Ok(Some(Bstat(0x0101)));
            }
            let Some(k) = d.keys.pop_front() else { return Ok(None) };
            d.read_pending = false;
            k
        };
        self.end_read(fob, key, io).map(Some)
    }
}

/// The native console protocol's records: the console's own data stream, for a client that
/// runs a console of its own instead of being shown the 5250 picture.  All of it is chosen
/// here (an emulator's protocol, not the S/38's); the bytes inside the records are the
/// console's, as the console IOM gave them or the program reads them.
///
/// A record is a type byte and its body.  Positions are zero-based buffer coordinates, rows
/// 0-15 and columns 0-63, and the data is EBCDIC.
///
/// From the system:
///
/// | Type | Record | Body |
/// |---|---|---|
/// | `00` | [`SCREEN`] | version, rows, columns, cursor row, cursor column, flags ([`FLAG_READ`], [`FLAG_LOCKED`], [`FLAG_ALARM`], [`FLAG_ATTENTION`]), the buffer row by row |
/// | `01` | [`WRITE`] | the FOB's command/response bytes A-F, then the write's data stream |
/// | `12` | [`READ`] | the FOB's command/response bytes A-F: a Read Modified is out |
/// | `13` | [`READ_END`] | how it ended: [`BY_KEY`], [`BY_DEVICE_END`], [`BY_CANCEL`] |
///
/// A client is sent a `SCREEN` when it attaches and whenever the buffer changed other than by
/// a write it was sent (another operator's key), then every other record as the console's
/// commands make it.  A client that applies the writes in order (the orders and control bytes
/// [`ConsoleDevice::write`], [`ConsoleDevice::keyboard`] and [`ConsoleDevice::indicators`] read)
/// holds the console's buffer, its keyboard, its alarm and its Attention indicator.
///
/// From the client:
///
/// | Type | Record | Body |
/// |---|---|---|
/// | `12` | [`REPLY`] | an attention key: the AID, the cursor's row and column, then `11 rr cc` and the data of each field the operator typed into |
/// | `FC` | [`SYS_REQ`] | System Request (none) |
///
/// A reply is queued for the next Read Modified, as a key on the console's keyboard is
/// ([`ConsoleDevice::key`]): it need not wait for a [`READ`].  A field's data never contains
/// X'11', which [`parse`] takes as the next field's start: the keyboard cannot key it (Hex
/// takes 4-F first).
///
/// The records kept ([`ConsoleDevice::keep_native`]) are transient, the link's and not the
/// console's state: a saved console state leaves them out, and a run resumed from one must
/// call `keep_native` again and send each native client a fresh [`SCREEN`], or a client
/// attaching after the resume is given the picture from before it.
pub mod native {
    use super::{Key, Typed, COLS, SIZE};

    /// The protocol's version, in [`SCREEN`].
    pub const VERSION: u8 = 1;
    /// The terminal type a client announces to be served the native protocol (RFC 1091; not a
    /// registered name).
    pub const TERMINAL_TYPE: &str = "S38-CONSOLE";

    pub const SCREEN: u8 = 0x00;
    pub const WRITE: u8 = super::WRITE;
    pub const READ: u8 = super::READ_MODIFIED;
    pub const READ_END: u8 = 0x13;
    /// [`SCREEN`]'s flags: a Read Modified is out; the keyboard is locked.
    pub const FLAG_READ: u8 = 0x80;
    pub const FLAG_LOCKED: u8 = 0x40;
    /// The audible alarm is on; the Attention indicator is lit.  A client that does not know
    /// them finds two flag bits it does not read: the version is as it was.
    pub const FLAG_ALARM: u8 = 0x20;
    pub const FLAG_ATTENTION: u8 = 0x10;
    /// How a read ended: an attention key's reply, the System Request read's device end
    /// ([`super::ConsoleDevice::SYSREQ_READ_END`]), OU 03's cancel.
    pub const BY_KEY: u8 = 0x01;
    pub const BY_DEVICE_END: u8 = 0x02;
    pub const BY_CANCEL: u8 = 0x03;

    pub const REPLY: u8 = super::READ_MODIFIED;
    /// Sys Req's place in the AID table (`[I]`).
    pub const SYS_REQ: u8 = 0xFC;

    /// What a client's record asks.
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub enum Input {
        Key(Key, Vec<Typed>),
        SysReq,
    }

    /// A client's record, or why it is not one.  A field's address past the buffer wraps, as a
    /// write's does; a cursor past it is refused.
    pub fn parse(rec: &[u8]) -> Result<Input, String> {
        match rec {
            [SYS_REQ] => Ok(Input::SysReq),
            [REPLY, aid, row, col, rest @ ..] => {
                if *row as usize >= super::ROWS || *col as usize >= COLS {
                    return Err(format!("a reply's cursor row {row} col {col} is outside the 16 x 64 buffer"));
                }
                let mut fields = Vec::new();
                let mut i = 0;
                while i < rest.len() {
                    if rest[i] != 0x11 || i + 2 >= rest.len() {
                        return Err(format!("a reply's field at +{} does not begin 11 rr cc", i + 4));
                    }
                    let at = (rest[i + 1] as usize * COLS + rest[i + 2] as usize) % SIZE;
                    let end = rest[i + 3..].iter().position(|&b| b == 0x11).map_or(rest.len(), |p| i + 3 + p);
                    fields.push((at, rest[i + 3..end].to_vec()));
                    i = end;
                }
                Ok(Input::Key(Key { aid: *aid, row: *row, col: *col }, fields))
            }
            [] => Err("an empty record".to_string()),
            [t, ..] => Err(format!("record type {t:02X} is not one a client sends (12 reply, FC Sys Req)")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use solstice_cpu_impi::address::VirtualAddress;

    /// SM1's stream: `11 00 00`, 16 rows, the attribute 24 at the last position, SBA
    /// row 15 col 0, IC.
    fn sm1_stream(row0: &str) -> Vec<u8> {
        let mut s = vec![0x11, 0x00, 0x00];
        let mut rows = vec![0x40u8; SIZE];
        for (k, c) in row0.bytes().enumerate() {
            rows[k] = solstice_formats::ebcdic::cp037_byte(c as char).unwrap();
        }
        rows[SIZE - 1] = 0x24;
        s.extend_from_slice(&rows);
        s.extend_from_slice(&[0x11, 0x0F, 0x00, 0x13]);
        s
    }

    #[test]
    fn a_write_fills_the_buffer_and_sets_the_cursor() {
        let mut d = ConsoleDevice::default();
        let s = sm1_stream("SOLSTICE");
        assert_eq!(s.len(), 0x407, "SM1's length X'407'");
        d.write(0, &s);
        assert_eq!(d.text()[0].trim_end(), "SOLSTICE");
        assert_eq!(d.cursor, 15 * COLS);
        assert_eq!(d.buffer[SIZE - 1], 0x24);
    }

    /// SM1's console IOM puts the first input field's row and column
    /// after the SBA at stream +X'403'; a panel without one leaves the field table's end mark
    /// X'FF' there.  The stream is taken whole and the cursor wraps to row 15 col 0.
    #[test]
    fn an_sba_past_the_buffer_wraps_and_the_write_completes() {
        let mut d = ConsoleDevice::default();
        let mut s = sm1_stream("PRESS ENTER TO INITIALIZE DASD");
        s[0x404] = 0xFF;
        assert_eq!(&s[0x403..], &[0x11, 0xFF, 0x00, 0x13], "SM1's stream shape");
        d.cursor = 3 * COLS + 7;
        d.write(0, &s);
        assert_eq!(d.cursor, 15 * COLS, "row FF col 00 wraps to row 15 col 0");
        assert_eq!(d.text()[0].trim_end(), "PRESS ENTER TO INITIALIZE DASD");
        d.write(0, &[0x11, 0x10, 0x00, 0xC1]);
        assert_eq!(d.buffer[0], 0xC1, "row 16 is row 0");
        d.write(0, &[0x11, 0x00, 0x41, 0xC2]);
        assert_eq!(d.buffer[COLS + 1], 0xC2, "col 65 of row 0 is col 1 of row 1");
    }

    #[test]
    fn a_key_ends_the_pending_read_with_aid_and_cursor() {
        let mut d = ConsoleDevice::default();
        d.write(0, &sm1_stream("PRESS ENTER"));
        d.keyboard(0x10);
        d.read_pending = true;
        assert!(d.key(Key { aid: 0xF1, row: 0x0F, col: 0 }, &[]));
        assert!(d.take_event() && !d.take_event());
        let k = d.keys.pop_front().unwrap();
        assert_eq!(d.read_modified_data(k), [0xF1, 0x0F, 0x00], "no input field: AID, row, col");
    }

    #[test]
    fn a_modified_field_comes_back_after_sba() {
        let mut d = ConsoleDevice::default();
        // row 1: attribute 30 (an input field) at col 9, data at 10.., protected 24 at col 14
        d.write(0, &[0x11, 0x01, 0x09, 0x30, 0x40, 0x40, 0x40, 0x40, 0x24]);
        d.keyboard(0x10);
        assert!(d.key(Key { aid: 0xF1, row: 1, col: 12 }, &[(COLS + 10, vec![0xC1, 0xC2])]));
        let k = d.keys.pop_front().unwrap();
        assert_eq!(d.read_modified_data(k), [0xF1, 1, 12, 0x11, 1, 10, 0xC1, 0xC2, 0x40, 0x40]);
    }

    #[test]
    fn the_5250_picture_places_the_buffer_and_opens_the_keyboard_for_a_read() {
        let mut d = ConsoleDevice::default();
        d.write(0, &sm1_stream("AB"));
        let ds = d.to_5250(5, 9);
        assert_eq!(&ds[..9], &[0x04, 0x40, 0x04, 0x11, 0x00, 0x00, 0x11, 5, 9], "no read: keyboard left locked");
        assert_eq!(&ds[9..11], &[0xC1, 0xC2]);
        assert!(ds.ends_with(&[0x13, 5 + 15, 9]));
        d.read_pending = true;
        d.keyboard(0x10);
        let ds = d.to_5250(5, 9);
        assert_eq!(ds[5], 0x08, "unlock");
        assert!(ds.ends_with(&[0x04, 0x52, 0x00, 0x00]), "a Read MDT Fields");
    }

    /// A Write's second control byte turns the audible alarm and the Attention indicator on
    /// and off, two bits each (GA21-9800-1 p.22), with the values CPF's writes carry: the
    /// device keeps them, and a screen record and Read Buffer's status give them.  The 5250
    /// picture shows neither.
    #[test]
    fn a_writes_control_byte_turns_the_alarm_and_the_attention_indicator_on_and_off() {
        let mut d = ConsoleDevice::default();
        let state = |d: &ConsoleDevice| (d.alarm, d.attention_light);
        let flags = |d: &ConsoleDevice| d.native_screen()[6] & (native::FLAG_ALARM | native::FLAG_ATTENTION);
        assert_eq!((state(&d), flags(&d), d.read_buffer_data()[2]), ((false, false), 0, 0x20 | 0x04 | 0x01));
        // an inquiry's display: lock, Attention on
        d.changed = false;
        d.keyboard(0x22);
        d.indicators(0x22);
        assert_eq!((state(&d), flags(&d), d.changed), ((false, true), native::FLAG_ATTENTION, true));
        assert_eq!(d.read_buffer_data()[2], 0x20 | 0x04 | 0x02, "the status in the bits a control value sets it by");
        // the 5250 picture's control character has nothing of it
        assert_eq!(d.to_5250(5, 9)[5], 0x00);
        // neither bit of a field: unchanged (a lock alone)
        d.indicators(0x20);
        assert_eq!(state(&d), (false, true));
        // a break message's display: unlock, alarm on; Attention as it was
        d.indicators(0x18);
        assert_eq!((state(&d), flags(&d)), ((true, true), native::FLAG_ALARM | native::FLAG_ATTENTION));
        assert_eq!(d.to_5250(5, 9)[5], 0x00, "nor of the alarm");
        // an ordinary display: alarm off; then Attention off; both bits of a field are off too
        d.indicators(0x14);
        assert_eq!(state(&d), (false, true));
        d.indicators(0x21);
        assert_eq!(state(&d), (false, false));
        d.indicators(0x0A);
        assert_eq!(state(&d), (true, true));
        d.indicators(0x0F);
        assert_eq!(state(&d), (false, false), "'11' is off");
        // a Read Modified's byte is the keyboard's alone: the same bits there move nothing
        d.keyboard(0x3A);
        assert_eq!(state(&d), (false, false));
    }

    /// An unprotected S/38 attribute (SM1's X'30') is a 5250 input field on the client, its
    /// length to the next attribute; what the operator types comes back with the field's MDT.
    #[test]
    fn an_input_field_is_a_5250_field_and_its_typing_comes_back() {
        let mut d = ConsoleDevice::default();
        // row 15: '===>' at 0, attribute 30 at 5, a 56-position field, attribute 24 at 62
        let mut s = vec![0x11, 0x0F, 0x00, 0x7E, 0x7E, 0x7E, 0x6E, 0x40, 0x30];
        s.extend_from_slice(&[0x40; 56]);
        s.extend_from_slice(&[0x24, 0x40, 0x11, 0x0F, 0x06, 0x13]);
        d.write(0, &s);
        d.read_pending = true;
        d.keyboard(0x10);
        let ds = d.to_5250(5, 9);
        let sf = [0x1D, 0x40, 0x00, 0x24, 0x00, 56];
        let at = ds.windows(6).position(|w| w == sf).expect("a Start Field for the X'30' attribute");
        assert_eq!(&ds[at - 5..at], &[0x7E, 0x7E, 0x7E, 0x6E, 0x40], "after '===> '");
        assert!(ds.ends_with(&[0x13, 5 + 15, 9 + 6, 0x04, 0x52, 0x00, 0x00]), "the cursor in the field");
        // the operator types DSPLOG (and the client sends two nulls)
        assert!(d.key(Key { aid: 0xF1, row: 15, col: 12 }, &[(15 * COLS + 6, vec![0xC4, 0xE2, 0xD7, 0xD3, 0xD6, 0xC7, 0x00, 0x00])]));
        let k = d.keys.pop_front().unwrap();
        let data = d.read_modified_data(k);
        assert_eq!(&data[..9], &[0xF1, 15, 12, 0x11, 15, 6, 0xC4, 0xE2, 0xD7]);
        assert_eq!(data.len(), 6 + 56, "the whole field: typed bytes, nulls as blanks, the rest as written");
        assert_eq!(&data[12..14], &[0x40, 0x40]);
        // the next write clears the field and its MDT
        d.write(0, &s);
        assert_eq!(d.read_modified_data(Key { aid: 0xF1, row: 15, col: 6 }).len(), 3);
    }

    /// Repeat through address fills up to and including the target (GA21-9331-01 p.23-6).
    #[test]
    fn repeat_through_address_includes_the_target() {
        let mut d = ConsoleDevice::default();
        d.write(0, &[0x11, 0x01, 0x00, 0x02, 0x01, 0x03, 0x5C, 0xC1]);
        assert_eq!(&d.text()[1][..6], "****A ");
    }

    /// Under the emulator extension (a write with [`EXT_BRIGHT`]) an attribute with the reserved
    /// bit on is the 5250 high-intensity attribute X'22' (SA21-9247-06); with underline X'26'.
    #[test]
    fn the_reserved_bit_shows_high_intensity_under_the_extension() {
        let mut d = ConsoleDevice::default();
        d.write(EXT_BRIGHT, &[0x11, 0x00, 0x00, 0x25, 0xC1, 0x24, 0x35, 0xC2, 0x24]);
        let ds = d.to_5250(5, 9);
        assert_eq!(&ds[9..15], &[0x22, 0xC1, 0x20, 0x26, 0xC2, 0x20]);
    }

    /// Without the extension (every S/38 program: SM1's control byte A is 00) the reserved bit
    /// changes nothing.
    #[test]
    fn the_reserved_bit_is_ignored_without_the_extension() {
        let mut d = ConsoleDevice::default();
        d.write(0, &[0x11, 0x00, 0x00, 0x25, 0xC1, 0x24, 0x35, 0xC2, 0x24]);
        let ds = d.to_5250(5, 9);
        assert_eq!(&ds[9..15], &[0x20, 0xC1, 0x20, 0x24, 0xC2, 0x20]);
    }

    /// SM1's first panel hides a `D` behind X'26' (protected, non-display: GA21-9331-01 Fig.
    /// 23-2): a 5250 client gets the non-display attribute X'27' there (SA21-9247-06).
    #[test]
    fn a_non_display_field_is_5250_non_display() {
        let mut d = ConsoleDevice::default();
        d.write(0, &[0x11, 0x0F, 0x3C, 0x26, 0xC4, 0x24, 0x24]);
        let ds = d.to_5250(5, 9);
        let at = ds.windows(2).position(|w| w == [0x27, 0xC4]);
        assert!(at.is_some(), "no X'27' before the D in {ds:02x?}");
    }

    /// Storage for a read's data and count: a flat byte array addressed by the low bits; the
    /// time of day `.1`.
    struct MemIo(Vec<u8>, u64);
    impl ChannelIo for MemIo {
        fn steps(&self) -> solstice_cpu_impi::address::Step {
            solstice_cpu_impi::address::Step(0)
        }
        fn time(&self) -> u64 {
            self.1
        }
        fn read(&mut self, va: VirtualAddress, n: usize) -> Result<Vec<u8>, solstice_cpu_impi::system::ChannelStop> {
            let a = va.bits() as usize;
            Ok(self.0[a..a + n].to_vec())
        }
        fn write(&mut self, va: VirtualAddress, data: &[u8]) -> Result<(), solstice_cpu_impi::system::ChannelStop> {
            let a = va.bits() as usize;
            self.0[a..a + data.len()].copy_from_slice(data);
            Ok(())
        }
        fn tracing(&self) -> bool {
            false
        }
        fn trace(&mut self, _: &str) {}
        fn operator(&mut self, _: &str) {}
    }

    /// Storage whose addresses from `.1` up are not in main store (a page fault for the OU
    /// task).
    struct FaultIo(Vec<u8>, u64);
    impl ChannelIo for FaultIo {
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
            if va.bits() + data.len() as u64 > self.1 {
                return Err(ChannelStop("program exception 12 address translation".into()));
            }
            let a = va.bits() as usize;
            self.0[a..a + data.len()].copy_from_slice(data);
            Ok(())
        }
        fn tracing(&self) -> bool {
            false
        }
        fn trace(&mut self, _: &str) {}
        fn operator(&mut self, _: &str) {}
    }

    /// A Read Buffer or Read Modified whose data address the channel cannot reach is the OU
    /// task's exception, not an I/O error (else CPF5244 and 07B6 after an IPL from disk); a
    /// Read Modified keeps its key for the FOB's retry.
    #[test]
    fn a_data_address_out_of_store_is_the_ou_tasks_exception() {
        let mut s = DisplayScreen { device: Arc::new(Mutex::new(ConsoleDevice::default())) };
        let fob = |command| FobData { at: VirtualAddress::new(0x100), ou: 2, command, control: 0x88, address: VirtualAddress::new(0x200), bytes: vec![], command_response: [0, 0x30, 0, 0, 4, 3] };
        let mut io = FaultIo(vec![0; 0x800], 0x400);
        assert!(s.fob(&fob(READ_BUFFER), &mut io).is_err(), "1,027 bytes past the page in store");
        s.device().keyboard(0x10);
        assert!(s.device().key(Key { aid: 0xF1, row: 3, col: 0x18 }, &[]));
        let mut short = FaultIo(vec![0; 0x800], 0x201);
        assert!(s.fob(&fob(READ_MODIFIED), &mut short).is_err());
        assert!(s.device().read_pending && s.device().keys.len() == 1, "the key waits for the retry");
        let mut io = FaultIo(vec![0; 0x800], 0x800);
        assert_eq!(s.fob(&fob(READ_MODIFIED), &mut io).ok().map(|e| matches!(e, FobEnd::Complete(Bstat::COMPLETE))), Some(true));
        assert_eq!(&io.0[0x200..0x203], &[0xF1, 3, 0x18]);
    }

    /// The operator's read (the keyboard open) gives way once to work waiting behind it: device
    /// end, the IOM's cancel ends it with no data; a later read may give way again.
    #[test]
    fn the_operators_read_gives_way_once_to_work_behind_it() {
        let mut s = DisplayScreen { device: Arc::new(Mutex::new(ConsoleDevice::default())) };
        let read = |cv1| FobData { at: VirtualAddress::new(0x100), ou: 2, command: READ_MODIFIED, control: 0x88, address: VirtualAddress::new(0x200), bytes: vec![], command_response: [0, cv1, 0, 0, 0, 0] };
        let mut io = MemIo(vec![0; 0x400], 0);
        assert!(!s.device().give_way(), "no read out");
        assert!(matches!(s.fob(&read(0x20), &mut io), Ok(FobEnd::Pending)));
        assert!(!s.device().give_way(), "the System Request read ends on its own time");
        assert!(matches!(s.fob(&read(0x30), &mut io), Ok(FobEnd::Pending)));
        assert!(s.device().give_way(), "the operator's read gives way");
        assert!(s.take_event() && s.device().take_attention(), "its device end");
        assert!(!s.device().give_way(), "once");
        assert_eq!(s.poll(&read(0x30), &mut io), Ok(None), "the read stays out until the IOM cancels it");
        assert!(matches!(s.fob(&FobData { ou: crate::s38::CONSOLE_PARTNER_OU, command: CANCEL, ..read(0) }, &mut io), Ok(FobEnd::Complete(_))));
        assert_eq!(s.poll(&read(0x30), &mut io), Ok(Some(Bstat(0x0101))), "cancelled: no data");
        assert!(matches!(s.fob(&read(0x30), &mut io), Ok(FobEnd::Pending)));
        assert!(s.device().give_way(), "the next read may give way again");
    }

    /// The IOM's System Request read (keyboard left locked, X'20') is owed device end after
    /// SYSREQ_READ_END; the operator's read (X'30' unlocks) waits for the operator, and the AID
    /// key that ends it brings device end after the read's completion.
    #[test]
    fn device_end_follows_an_aid_key_and_ends_the_system_request_read() {
        let mut s = DisplayScreen { device: Arc::new(Mutex::new(ConsoleDevice::default())) };
        let read = |cv1| FobData { at: VirtualAddress::new(0x100), ou: 2, command: READ_MODIFIED, control: 0x88, address: VirtualAddress::new(0x200), bytes: vec![], command_response: [0, cv1, 0, 0, 0, 0] };
        let issued = 5 * solstice_cpu_impi::system::TOD_HZ;
        let mut io = MemIo(vec![0; 0x400], issued);
        assert!(matches!(s.fob(&read(0x20), &mut io), Ok(FobEnd::Pending)));
        assert_eq!(s.device().due(issued + ConsoleDevice::SYSREQ_READ_END - 1), None, "not before its time");
        assert!(!s.take_event() && !s.device().take_attention(), "not before its time");
        assert_eq!(s.device().due(issued + ConsoleDevice::SYSREQ_READ_END), Some(ConsoleDevice::SYSREQ_READ_END), "out 2 s of the guest's time");
        assert!(s.take_event() && s.device().take_attention(), "the System Request read's device end");
        assert_eq!(s.device().due(u64::MAX), None, "one device end");
        // the IOM cancels it (OU 03) and, after the request, issues the operator's read
        assert!(matches!(s.fob(&FobData { ou: crate::s38::CONSOLE_PARTNER_OU, command: CANCEL, ..read(0) }, &mut io), Ok(FobEnd::Complete(_))));
        assert!(s.take_event(), "the cancel ends the read");
        assert_eq!(s.poll(&read(0x20), &mut io), Ok(Some(Bstat(0x0101))));
        assert!(s.take_event() && s.device().take_attention(), "device end after the cancelled read too");
        assert!(matches!(s.fob(&read(0x30), &mut io), Ok(FobEnd::Pending)));
        assert!(s.device().sysreq_read.is_none(), "no device end owed: the operator answers it");
        assert_eq!(s.device().due(u64::MAX), None, "the operator's read is not timed");
        assert!(!s.take_event() && !s.device().take_attention(), "the operator's read is not ended for them");
        assert!(s.device().key(Key { aid: 0xF1, row: 3, col: 0x18 }, &[]));
        assert!(s.take_event());
        assert_eq!(s.poll(&read(0x30), &mut io), Ok(Some(Bstat::COMPLETE)));
        assert_eq!(&io.0[0x200..0x203], &[0xF1, 3, 0x18]);
        assert!(s.device().take_attention(), "device end after the read's completion");
    }

    /// A Cancel leaves the keyboard locked (GA21-9331-01 p.23-4), so a key a client sends after
    /// the read it saw was cancelled is not taken: nothing is queued, the data it typed does not
    /// reach the buffer, and the next read waits for the operator instead of ending with that
    /// key and no field.
    #[test]
    fn a_cancel_locks_the_keyboard_and_a_key_sent_after_it_is_not_taken() {
        let mut s = DisplayScreen { device: Arc::new(Mutex::new(ConsoleDevice::default())) };
        // row 1: an input field at col 2, four positions, then a protected attribute
        let write = |cv0: u8| FobData { at: VirtualAddress::new(0x100), ou: 2, command: WRITE, control: 0x88, address: VirtualAddress::new(0x200), bytes: vec![0x11, 0x01, 0x02, 0x30, 0x40, 0x40, 0x40, 0x40, 0x24], command_response: [cv0, 0x20, 0, 0, 0, 8] };
        let read = |cv1| FobData { command: READ_MODIFIED, bytes: vec![], command_response: [0, cv1, 0, 0, 0, 0], ..write(0) };
        let cancel = FobData { ou: crate::s38::CONSOLE_PARTNER_OU, command: CANCEL, ..read(0) };
        let mut io = MemIo(vec![0; 0x400], 0);
        s.device().keep_native();
        assert!(matches!(s.fob(&write(0x04), &mut io), Ok(FobEnd::Complete(_))));
        assert!(matches!(s.fob(&read(0x30), &mut io), Ok(FobEnd::Pending)));
        assert!(!s.device().keyboard_locked, "the operator's read opens the keyboard");
        // the system cancels the read (a break message to show)
        assert!(matches!(s.fob(&cancel, &mut io), Ok(FobEnd::Complete(_))));
        assert!(s.device().keyboard_locked, "the Cancel locks the keyboard");
        assert_eq!(s.poll(&read(0x30), &mut io), Ok(Some(Bstat(0x0101))));
        s.device().changed = false;
        // the client had not seen that yet: its Enter with the field it typed
        assert!(!s.device().key(Key { aid: 0xF1, row: 1, col: 5 }, &[(COLS + 3, vec![0xC1, 0xC2])]), "a locked keyboard takes no key");
        assert!(s.device().keys.is_empty() && s.device().changed, "nothing queued; the client is shown the buffer again");
        assert_eq!(&s.device().buffer[COLS + 2..COLS + 5], &[0x30, 0x40, 0x40], "no data, no MDT");
        // the system writes the display again and reads: the read waits
        assert!(matches!(s.fob(&write(0x05), &mut io), Ok(FobEnd::Complete(_))));
        assert!(matches!(s.fob(&read(0x30), &mut io), Ok(FobEnd::Pending)));
        assert_eq!(s.poll(&read(0x30), &mut io), Ok(None), "not ended by a key with no field");
        // and takes the key the operator presses now
        assert!(s.device().key(Key { aid: 0xF1, row: 1, col: 5 }, &[(COLS + 3, vec![0xC1, 0xC2])]));
        assert_eq!(s.poll(&read(0x30), &mut io), Ok(Some(Bstat::COMPLETE)));
        assert_eq!(&io.0[0x200..0x20C], &[0xF1, 1, 5, 0x11, 1, 3, 0xC1, 0xC2, 0x40, 0x40, 0, 0]);
        // a Cancel with no read out locks the keyboard too, and a native client is sent it
        assert!(matches!(s.fob(&FobData { command_response: [0, 0x10, 0, 0, 0, 8], ..write(0) }, &mut io), Ok(FobEnd::Complete(_))));
        s.device().take_native();
        s.take_event();
        assert!(matches!(s.fob(&cancel, &mut io), Ok(FobEnd::Complete(_))));
        assert!(s.device().keyboard_locked && !s.take_event(), "locked; no read to end");
        let got = s.device().take_native();
        assert_eq!(got.len(), 1);
        assert_eq!((got[0][0], got[0][6] & native::FLAG_LOCKED), (native::SCREEN, native::FLAG_LOCKED));
    }

    /// A record typed on one display that reaches the console with another up is told by its
    /// fields: they begin no input field there.
    #[test]
    fn a_record_typed_on_another_display_is_told_by_its_fields() {
        let mut d = ConsoleDevice::default();
        // an input field at row 1 col 2, a protected one at col 7
        d.write(0x04, &[0x11, 0x01, 0x02, 0x30, 0x40, 0x40, 0x40, 0x40, 0x24, 0xC1]);
        let field = |at: usize| vec![(at, vec![0xC1, 0xC2])];
        assert!(d.typed_here(&field(COLS + 3)));
        assert!(d.typed_here(&[]), "a bare key does not tell");
        assert!(!d.typed_here(&field(COLS + 4)), "inside the field, not its start");
        assert!(!d.typed_here(&field(COLS + 8)), "a protected field");
        assert!(!d.typed_here(&field(5 * COLS + 3)), "no field");
        assert!(!d.typed_here(&field(0)));
        assert!(!d.typed_here(&[field(COLS + 3), field(5 * COLS + 3)].concat()), "one of two");
    }

    /// With the keyboard unlocked and no read out the console takes keying up to a function
    /// key and locks; a Read Modified next completes at once with the data; another command
    /// leaves the data and its MDT, and a keyboard unlock loses the key (GA21-9331-01 p.23-4).
    #[test]
    fn a_key_with_no_read_out_ends_the_next_read_and_an_unlock_loses_it() {
        let mut s = DisplayScreen { device: Arc::new(Mutex::new(ConsoleDevice::default())) };
        let write = |cv1: u8, stream: &[u8]| FobData { at: VirtualAddress::new(0x100), ou: 2, command: WRITE, control: 0x88, address: VirtualAddress::new(0x200), bytes: stream.to_vec(), command_response: [0, cv1, 0, 0, 0, stream.len() as u8 - 1] };
        let read = |cv1| FobData { command: READ_MODIFIED, bytes: vec![], command_response: [0, cv1, 0, 0, 0, 0], ..write(0, &[0]) };
        let field = [0x11, 0x01, 0x02, 0x30, 0x40, 0x40, 0x40, 0x40, 0x24];
        let enter = Key { aid: 0xF1, row: 1, col: 5 };
        let mut io = MemIo(vec![0; 0x400], 0);
        // a write unlocks the keyboard; no read is out
        assert!(matches!(s.fob(&write(0x10, &field), &mut io), Ok(FobEnd::Complete(_))));
        assert!(s.device().key(enter, &[(COLS + 3, vec![0xC1, 0xC2])]));
        assert!(s.device().keyboard_locked && !s.take_event(), "the key locks the keyboard; no read to end");
        assert!(!s.device().key(enter, &[]), "and a second key is not taken");
        // the next command is a Read Modified: it completes at once, the keyboard left locked
        assert!(matches!(s.fob(&read(0x30), &mut io), Ok(FobEnd::Complete(Bstat::COMPLETE))));
        assert_eq!(&io.0[0x200..0x20A], &[0xF1, 1, 5, 0x11, 1, 3, 0xC1, 0xC2, 0x40, 0x40]);
        assert!(s.device().keyboard_locked && !s.device().read_pending);
        // again, but the next command is a write that unlocks the keyboard: the key is lost,
        // the data stays with its MDT
        assert!(matches!(s.fob(&write(0x10, &[0x11, 0x00, 0x00, 0x40]), &mut io), Ok(FobEnd::Complete(_))));
        assert!(s.device().key(Key { aid: 0xF4, row: 1, col: 5 }, &[(COLS + 3, vec![0xC3])]));
        assert!(matches!(s.fob(&write(0x10, &[0x11, 0x00, 0x00, 0x40]), &mut io), Ok(FobEnd::Complete(_))));
        assert!(s.device().keys.is_empty(), "the function key's identity is lost");
        assert_eq!(&s.device().buffer[COLS + 2..COLS + 4], &[0x30 | ATTR_MDT, 0xC3], "the data stays, MDT on");
        assert!(matches!(s.fob(&read(0x30), &mut io), Ok(FobEnd::Pending)));
    }

    /// The native records follow the console's commands: a write with its command/response
    /// bytes and stream, a read begun, how each read ended; nothing is kept until asked.
    #[test]
    fn the_native_records_follow_the_commands() {
        let mut s = DisplayScreen { device: Arc::new(Mutex::new(ConsoleDevice::default())) };
        let write = |stream: &[u8]| FobData { at: VirtualAddress::new(0x100), ou: 2, command: WRITE, control: 0x88, address: VirtualAddress::new(0x200), bytes: stream.to_vec(), command_response: [0x04, 0x10, 0, 0, 0, stream.len() as u8 - 1] };
        let read = |cv1| FobData { command: READ_MODIFIED, bytes: vec![], command_response: [0, cv1, 0, 0, 0, 0], ..write(&[0]) };
        let mut io = MemIo(vec![0; 0x1000], 0);
        assert!(matches!(s.fob(&write(&[0xC1]), &mut io), Ok(FobEnd::Complete(_))));
        assert!(s.device().take_native().is_empty(), "nothing kept before keep_native");
        s.device().keep_native();
        assert!(matches!(s.fob(&write(&[0x11, 0x01, 0x02, 0x30, 0x13]), &mut io), Ok(FobEnd::Complete(_))));
        assert!(matches!(s.fob(&read(0x30), &mut io), Ok(FobEnd::Pending)));
        assert!(s.device().key(Key { aid: 0xF1, row: 1, col: 3 }, &[(67, vec![0xC2])]));
        assert_eq!(s.poll(&read(0x30), &mut io), Ok(Some(Bstat::COMPLETE)));
        let got = s.device().take_native();
        assert_eq!(
            got,
            vec![
                vec![native::WRITE, 0x04, 0x10, 0, 0, 0, 4, 0x11, 0x01, 0x02, 0x30, 0x13],
                vec![native::READ, 0, 0x30, 0, 0, 0, 0],
                vec![native::READ_END, native::BY_KEY],
            ]
        );
        assert!(s.device().take_native().is_empty(), "taken once");
        let screen = s.device().native_screen();
        assert_eq!(&screen[..7], &[native::SCREEN, native::VERSION, 16, 64, 1, 3, native::FLAG_LOCKED], "cursor at the IC, the key locked the keyboard, no read out");
        assert_eq!(screen.len(), 7 + SIZE);
        assert_eq!(&screen[7 + 66..7 + 68], &[0x38, 0xC2], "the field's MDT on, its data in");
    }

    #[test]
    fn a_clients_reply_and_sys_req_parse() {
        assert_eq!(native::parse(&[0xFC]), Ok(native::Input::SysReq));
        assert_eq!(
            native::parse(&[0x12, 0xF1, 0, 12, 0x11, 0, 10, 0xC1, 0xC2, 0x11, 0x10, 1, 0xC3]),
            Ok(native::Input::Key(Key { aid: 0xF1, row: 0, col: 12 }, vec![(10, vec![0xC1, 0xC2]), (1, vec![0xC3])])),
            "a field's address past the buffer wraps"
        );
        assert_eq!(native::parse(&[0x12, 0xF3, 15, 63]), Ok(native::Input::Key(Key { aid: 0xF3, row: 15, col: 63 }, vec![])));
        assert!(native::parse(&[0x12, 0xF1, 16, 0]).is_err(), "a cursor past the buffer");
        assert!(native::parse(&[0x12, 0xF1, 0, 0, 0xC1]).is_err(), "data with no field address");
        assert!(native::parse(&[0x01, 0x00]).is_err(), "a write is the system's");
        assert!(native::parse(&[]).is_err());
    }

    /// The device's state reads back as the same bytes, with what a write and the give-way
    /// left: a lit Attention light and alarm, and a read that has given way gives way no more.
    #[test]
    fn the_indicators_and_a_read_that_gave_way_survive_a_snapshot() {
        let blob = |d: &ConsoleDevice| {
            let mut w = solstice_formats::state::Writer::new();
            d.save_state(&mut w);
            w.into_bytes()
        };
        let mut a = ConsoleDevice { read_pending: true, ..ConsoleDevice::default() };
        a.keyboard(0x10);
        a.indicators(0x0A);
        assert!(a.give_way());
        let bytes = blob(&a);
        let mut b = ConsoleDevice::default();
        let mut r = solstice_formats::state::Reader::new(&bytes, "S38D");
        b.load_state(&mut r).unwrap();
        r.finish().unwrap();
        assert_eq!(blob(&b), bytes, "read back as the same bytes");
        assert_eq!((b.alarm, b.attention_light), (true, true), "the alarm and the Attention light as they were");
        assert_eq!(b.read_buffer_data()[2] & 0x0F, 0x08 | 0x02, "Read Buffer's status says so");
        assert!(!b.give_way(), "the read gave way before the snapshot: not twice");
    }
}
