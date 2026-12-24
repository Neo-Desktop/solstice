//! The control panel without its firmware: the emulator's stand-in for the panel's 8031 and
//! its board.
//!
//! The panel's firmware is on no media, so the card's own program has nothing to load it
//! from.  What the card and the operator see of the panel is small: frames of four bytes each
//! way, a keylock and five keys, sixteen characters, the system's power, and two bytes the
//! panel's battery keeps.  The stand-in is a state machine over those: a frame from the card,
//! a key or the keylock, and the panel's timer tick go in; a frame to the card, the display,
//! the power and the kept bytes come out.
//!
//! The panel's time is counted in the ticks of its timer ([`TICK_CYCLES`] machine cycles, 32 ms
//! on the panel's 7.3728 MHz crystal): a key closed on two ticks in a row is one press, a held Select key
//! repeats after 16 ticks and then every 6, Enter blanks the display for 6, the card's answer
//! to Enter is awaited for 2.
//!
//! Frames from the card:
//!
//! | frame | the panel |
//! |---|---|
//! | `02 ..` | answers `F2 kk tt ff`: the keylock (01 Secure, 02 Manual, 04 Normal, 08 Auto), the kept IPL type byte, and 80 substitute data being keyed + 40 function limits given + 20 the IPL not complete |
//! | `04 00 ..`, `04 08 ..` | answers `F4 02 oo 00`: how the system came on (the first kept byte's low bits); `04 08` sets bit 4 there first |
//! | `04 80`, `04 84`, `04 88` | switches the system's power off |
//! | `03 aa bb cc` | the function limits: the highest of 12-19, of 20-49 and of 50-99 the operator may select (00: none); all zero asks for them, answered `F3 aa bb cc` |
//! | `00 08 ..` | back to function 01 |
//! | `00 40 ..` | the IPL is complete: functions 12 and up open |
//! | `00 80 ..` | the power off the operator asked for with Delayed Off may go ahead; otherwise the IPL is not complete again and function 01 shows |
//! | `00 20 ..` | lamps and limits reset |
//! | `00 10 pp qq` | a lamp (00, 01, F0 both) on (0F) or off (F0) |
//! | `00 02 ..`, `00 04 ..` | echoed |
//! | `01 02 0t 00` | the IPL type byte set to t |
//! | `01 01 hh ll`, `01 02 hh ll` | after Enter on a function 12-19: the two halves of its data |
//! | `01 F0 00 00`, `01 F0 FF 00` | after Enter on a function 20 and up: done (`FFFF`), or substitute data wanted (`**`) |
//! | first byte 05 or more | a reference code: kept, and shown as function 11 |
//!
//! Frames from the panel: the answers above; `01 ff 00 00` for Enter on a function 12-19 and
//! `F1 ff 00 00` (`F1 ff dd 80` with substitute data) on 20 and up; `04 22 oo 00` when the
//! operator presses Delayed Off with the keylock in Manual.
//!
//! What the stand-in does not have stops the card with [`NotProvided`], naming it.

use crate::panel::{Key, Keylock};
use solstice_formats::state::{Reader, StateError, Writer};
use std::collections::VecDeque;

/// One timer tick, in the panel's machine cycles ([`crate::panel::cycles_ns`]).
pub const TICK_CYCLES: u64 = 19_661;
/// After the panel gets its standby power: function 01 shows, and inputs are taken.
const COLD_SHOWS: u64 = 5;
const COLD_ENDS: u64 = 86;
/// After the Power On key is taken: the display restarts, the system's power comes on, and
/// the card may talk.
const ON_SHOWS: u64 = 1;
const ON_POWER: u64 = 5;
const ON_LINK: u64 = 45;
/// After a power off the panel takes no input for this long (24.5 s).
const LOCKED_OUT: u64 = 1_246;
/// Enter's blank display, and the wait for the card's answer to it.
const BLANK: u64 = 6;
const ANSWER: u64 = 2;
/// A held Select key's first repeat, in ticks, and the following ones' period, in hundredths
/// of a tick (each step's display takes the firmware part of a tick).
const REPEAT_FIRST: u64 = 17;
const REPEAT_NEXT: u64 = 643;

const FULL: u8 = 0xFF;

/// Something of the panel's the stand-in does not have: the card stops with it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NotProvided {
    pub what: &'static str,
    /// The card's frame that asked for it, when one did.
    pub frame: Option<[u8; 4]>,
}

/// What became of a frame from the card.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Taken {
    /// Taken; no answer follows.
    Ended,
    Reply([u8; 4]),
    /// The panel does not listen (the system's power is off): the frame is lost.
    Lost,
}

/// What an Enter or the power switch waits for from the card.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Waiting {
    Nothing,
    /// Function 12-19's data: its first half by this tick, then its second.
    Data { second: bool, by: u64 },
    /// A function 20 and up's answer by this tick: `01 F0`, or its data as for 12-19.
    Service { by: u64 },
    /// The card's word that the power may go.
    PowerOff,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct State {
    ticks: u64,
    power: bool,
    link_open: bool,
    /// The tick the Power On key was taken at, while the power comes on.
    coming_on: Option<u64>,
    /// No input before this tick: the cold start, and the time after a power off.
    deaf_until: u64,
    keylock: Keylock,
    key: Option<Key>,
    /// The key closed at the last tick, and for how many ticks.
    closed: Option<(Key, u64)>,
    function: u8,
    /// Function 02 open for change: the type being chosen.
    choosing: Option<u8>,
    /// Bits 2-3 of the type byte as the operator's choice stores them.
    stepped: bool,
    /// Substitute data: asked for (`**`), and keyed.
    prompt: bool,
    substitute: Option<u8>,
    limits: [u8; 3],
    ipl_pending: bool,
    reports: bool,
    code: Option<[u8; 4]>,
    /// One of the panel's own codes stands in function 11 (`CCCC`, `AADD`).
    panel_code: Option<[u8; 4]>,
    /// The card's reference code stands: function 11 shows it and functions 12-19 may be asked
    /// for.
    data_open: bool,
    /// The operator has pressed a key since the power came on or the card's last `00 08`: a
    /// reference code does not take the display from them (after a `00 08` it always does).
    touched: bool,
    lamp_test: bool,
    lamps: [bool; 2],
    waiting: Waiting,
    blank_until: u64,
    kept: [u8; 2],
    shown: [u8; 16],
    out: VecDeque<[u8; 4]>,
    /// A frame of the panel's own went out and the answer's time has not started.
    unsent: bool,
    /// How often the card's answer to an Enter came too late (`11     0000 CCCC`).
    late: u64,
    /// The card's answer to the Enter that timed out, still to come: 0 none, 1 its first
    /// frame, 2 its second.  It is taken and dropped: the panel showed `CCCC` for it.
    late_answer: u8,
    stop: Option<NotProvided>,
}

fn hex(n: u8) -> u8 {
    b"0123456789ABCDEF"[usize::from(n & 15)]
}

impl State {
    /// The panel as its standby power comes: the system's power off, nothing kept.
    pub fn new() -> State {
        let mut s = State {
            ticks: 0,
            power: false,
            link_open: false,
            coming_on: None,
            deaf_until: COLD_ENDS,
            keylock: Keylock::Normal,
            key: None,
            closed: None,
            function: 1,
            choosing: None,
            stepped: false,
            prompt: false,
            substitute: None,
            limits: [0; 3],
            ipl_pending: true,
            reports: false,
            code: None,
            panel_code: None,
            data_open: false,
            touched: false,
            lamp_test: false,
            lamps: [false; 2],
            waiting: Waiting::Nothing,
            blank_until: 0,
            kept: [0; 2],
            shown: [b' '; 16],
            out: VecDeque::new(),
            unsent: false,
            late: 0,
            late_answer: 0,
            stop: None,
        };
        s.show_panel_code(*b"FFFF");
        s
    }

    pub fn press(&mut self, key: Key) {
        self.key = Some(key);
    }

    pub fn release(&mut self, key: Key) {
        if self.key == Some(key) {
            self.key = None;
        }
    }

    pub fn set_keylock(&mut self, position: Keylock) {
        self.keylock = position;
    }

    pub fn keylock(&self) -> Keylock {
        self.keylock
    }

    pub fn ticks(&self) -> u64 {
        self.ticks
    }

    pub fn system_power(&self) -> bool {
        self.power
    }

    pub fn ready_for_card(&self) -> bool {
        self.power && self.link_open
    }

    pub fn kept(&self) -> [u8; 2] {
        self.kept
    }

    pub fn set_kept(&mut self, kept: [u8; 2]) {
        self.kept = kept;
        if self.function == 1 && self.ticks >= COLD_SHOWS {
            self.show_type(1, self.kept[1] & 3);
        }
    }

    /// How often the card's answer to an Enter came too late, since the last look.
    pub fn take_late(&mut self) -> u64 {
        std::mem::take(&mut self.late)
    }

    /// What stopped the stand-in, once.
    pub fn take_stop(&mut self) -> Option<NotProvided> {
        self.stop.take()
    }

    /// The sixteen characters.
    pub fn display(&self) -> [u8; 16] {
        if self.ticks < self.blank_until {
            [b' '; 16]
        } else {
            self.shown
        }
    }

    /// The lamps: system attention, and the other one the card lights.
    pub fn lamps(&self) -> [bool; 2] {
        self.lamps
    }

    /// The next frame of the panel's own for the card, when the link is free for it.
    pub fn take_out(&mut self) -> Option<[u8; 4]> {
        let f = self.out.pop_front()?;
        if self.unsent && self.out.is_empty() {
            self.unsent = false;
            match &mut self.waiting {
                Waiting::Data { by, .. } | Waiting::Service { by } => *by = self.ticks + ANSWER,
                _ => {}
            }
        }
        Some(f)
    }

    fn manual(&self) -> bool {
        self.keylock == Keylock::Manual
    }

    fn keylock_code(&self) -> u8 {
        match self.keylock {
            Keylock::Secure => 0x01,
            Keylock::Manual => 0x02,
            Keylock::Normal => 0x04,
            Keylock::Auto => 0x08,
        }
    }

    // ---- the display ----

    fn show_function(&mut self, function: u8) {
        self.shown = [b' '; 16];
        self.shown[0] = b'0' + function / 10 % 10;
        self.shown[1] = b'0' + function % 10;
    }

    fn show_type(&mut self, function: u8, ipl_type: u8) {
        self.show_function(function);
        self.shown[9] = b'A' + (ipl_type & 3);
    }

    fn show_data(&mut self, function: u8, data: [u8; 4]) {
        self.show_function(function);
        for (i, b) in data.iter().enumerate() {
            let at = if i < 2 { 7 + 2 * i } else { 12 + 2 * (i - 2) };
            self.shown[at] = hex(b >> 4);
            self.shown[at + 1] = hex(*b);
        }
    }

    /// One of the panel's own codes, in function 11: `11     0000 XXXX`.
    fn show_panel_code(&mut self, code: [u8; 4]) {
        self.show_function(11);
        self.shown[7..11].copy_from_slice(b"0000");
        self.shown[12..16].copy_from_slice(&code);
    }

    fn show_substitute(&mut self) {
        if self.prompt && self.substitute.is_none() {
            self.shown[2..4].copy_from_slice(b"**");
        } else if let Some(d) = self.substitute {
            self.shown[2] = hex(d >> 4);
            self.shown[3] = hex(d);
        }
    }

    /// The function's own display, as selecting it or the card's `00 08` leaves it.
    fn show_selected(&mut self) {
        match self.function {
            1 => self.show_type(1, self.kept[1] & 3),
            f => self.show_function(f),
        }
    }

    // ---- power ----

    fn power_off(&mut self) {
        self.power = false;
        self.link_open = false;
        self.coming_on = None;
        self.kept[0] &= !0x08;
        self.data_open = false;
        self.deaf_until = self.ticks + LOCKED_OUT;
        self.waiting = Waiting::Nothing;
        self.out.clear();
        self.unsent = false;
        self.blank_until = 0;
        self.choosing = None;
        self.prompt = false;
        self.substitute = None;
        self.lamp_test = false;
        self.limits = [0; 3];
        self.ipl_pending = true;
        self.reports = false;
        self.function = 1;
        self.show_selected();
    }

    fn power_on_key(&mut self) {
        if self.power || self.coming_on.is_some() {
            return;
        }
        if !matches!(self.keylock, Keylock::Manual | Keylock::Normal) {
            self.function = 11;
            self.panel_code = Some(*b"AADD");
            self.show_panel_code(*b"AADD");
            return;
        }
        self.coming_on = Some(self.ticks);
        self.kept[0] |= 0x88;
        self.function = 1;
        self.choosing = None;
        self.lamp_test = false;
        self.code = None;
        self.panel_code = None;
        self.data_open = false;
        self.touched = false;
        self.limits = [0; 3];
        self.ipl_pending = true;
        self.reports = false;
        self.lamps = [false; 2];
    }

    // ---- the operator's functions ----

    /// Functions 12-19 are open: the card's reference code stands, and it gave their limit.
    fn data_to(&self) -> Option<u8> {
        (self.data_open && self.limits[0] != 0).then_some(self.limits[0])
    }

    /// Past function 11 and the data functions, upward: the service functions 20 and up and
    /// the ones from 50, as far as the card's limits open them; else back to 01.
    fn up_service(&self, from: u8) -> u8 {
        if !self.manual() || self.ipl_pending {
            return 1;
        }
        let [_, service, upper] = self.limits;
        let mut f = from;
        if service != 0 {
            f = f.max(19);
            if f < service {
                return f + 1;
            }
        }
        if upper == 0 {
            return 1;
        }
        f = f.max(49);
        if f < upper {
            f + 1
        } else {
            1
        }
    }

    /// The function Select's upper half steps to.
    fn up(&self) -> u8 {
        let f = self.function;
        if f < 11 {
            return match (self.manual(), f) {
                (false, 4) | (true, 4) if self.code_stands() => 11,
                (false, 4) => 1,
                (false, 1) => 4,
                (false, _) => 1,
                (true, 2) if !self.power => 4,
                (true, 4) => self.up_service(f),
                (true, _) => f + 1,
            };
        }
        if self.ipl_pending || self.limits == [0; 3] {
            return 1;
        }
        match self.data_to() {
            Some(to) if f < to => f + 1,
            _ => self.up_service(f),
        }
    }

    /// Function 11 or the highest data function, going down into them.
    fn down_into_data(&self) -> u8 {
        if !self.code_stands() {
            4
        } else {
            match self.data_to() {
                Some(_) if self.ipl_pending => 4,
                Some(to) => to,
                None => 11,
            }
        }
    }

    /// The function Select's lower half steps to.
    fn down(&self) -> u8 {
        let f = self.function;
        let low = |f: u8| match (self.manual(), f) {
            (true, 4) => {
                if self.power {
                    3
                } else {
                    2
                }
            }
            (true, 0 | 1) => {
                let [_, service, upper] = self.limits;
                if self.ipl_pending {
                    if self.code_stands() {
                        11
                    } else {
                        4
                    }
                } else if upper != 0 {
                    upper
                } else if service != 0 {
                    service
                } else {
                    self.down_into_data()
                }
            }
            (true, _) => f - 1,
            (false, 4) => 1,
            (false, _) => self.down_into_data(),
        };
        if self.ipl_pending || self.limits == [0; 3] {
            return if f >= 11 { 4 } else { low(f) };
        }
        let in_data = |f: u8| {
            if !self.code_stands() {
                4
            } else if !self.data_open {
                11
            } else {
                f - 1
            }
        };
        match f {
            11 => 4,
            0..=10 => low(f),
            12..=19 => in_data(f),
            _ if !self.manual() => in_data(f),
            50 if self.limits[1] != 0 => self.limits[1],
            20 | 50 => self.down_into_data(),
            _ => f - 1,
        }
    }

    /// Function 11 has something to show.
    fn code_stands(&self) -> bool {
        self.data_open || self.panel_code.is_some()
    }

    fn select(&mut self, up: bool) {
        if let Some(t) = self.choosing.filter(|_| self.manual() && self.function == 2) {
            let t = if up { (t + 1) & 3 } else { (t + 3) & 3 };
            self.choosing = Some(t);
            self.stepped = true;
            self.show_type(2, t);
            return;
        }
        self.choosing = None;
        if self.prompt {
            let d = match self.substitute {
                None => 0,
                Some(d) if up => d.wrapping_add(1),
                Some(d) => d.wrapping_sub(1),
            };
            self.substitute = Some(d);
            self.show_function(self.function);
            self.show_substitute();
            return;
        }
        self.lamp_test = false;
        self.function = if up { self.up() } else { self.down() };
        self.show_function(self.function);
    }

    /// Function 11's display: the panel's own code if one stands, else the card's.
    fn show_11(&mut self) {
        match (self.panel_code, self.code) {
            (Some(c), _) => self.show_panel_code(c),
            (None, Some(c)) => self.show_data(11, c),
            (None, None) => self.show_function(11),
        }
    }

    fn enter(&mut self) {
        self.blank_until = self.ticks + BLANK;
        match self.function {
            2 if !self.manual() => {
                self.function = 1;
                self.choosing = None;
                self.blank_until = 0;
                self.show_function(1);
            }
            2 => match self.choosing.take() {
                None => {
                    let t = self.kept[1] & 3;
                    self.choosing = Some(t);
                    self.stepped = false;
                    self.show_type(2, t);
                }
                Some(t) => {
                    let mode = if self.stepped { 0x08 } else { self.kept[1] & 0x0C };
                    self.kept[1] = mode | t;
                    self.show_function(2);
                }
            },
            3 => self.stop = Some(NotProvided { what: "Enter on function 03 (the IPL request line to the card)", frame: None }),
            4 => {
                self.lamp_test = true;
                self.shown = [b' '; 16];
                for at in (0..4).chain(7..11).chain(12..16) {
                    self.shown[at] = FULL;
                }
            }
            11 => self.show_11(),
            12..=19 if !self.data_open => self.show_11(),
            f @ 12..=19 if self.power => {
                self.send([0x01, f, 0, 0]);
                self.waiting = Waiting::Data { second: false, by: u64::MAX };
                self.late_answer = 0;
                self.show_function(f);
            }
            f @ 20..=99 if self.power => {
                let frame = match self.substitute {
                    Some(d) => [0xF1, f, d, 0x80],
                    None => [0xF1, f, 0, 0],
                };
                self.send(frame);
                self.waiting = Waiting::Service { by: u64::MAX };
                self.late_answer = 0;
                self.show_function(f);
                self.show_substitute();
            }
            _ => self.show_selected(),
        }
    }

    /// A frame of the panel's own, whose answer the panel waits for.
    fn send(&mut self, frame: [u8; 4]) {
        self.out.push_back(frame);
        self.unsent = true;
    }

    fn delayed_off(&mut self) {
        if !self.power || !self.manual() {
            return;
        }
        if self.ipl_pending {
            // the system is not up to be asked: the power goes at once
            self.power_off();
            return;
        }
        self.out.push_back([0x04, 0x22, self.kept[0] & 0x7F, 0]);
        self.kept[0] &= !0x80;
        self.waiting = Waiting::PowerOff;
    }

    fn key_event(&mut self, key: Key) {
        self.touched |= self.power;
        match key {
            Key::PowerOn => self.power_on_key(),
            Key::DelayedOff => self.delayed_off(),
            Key::SelectUp => self.select(true),
            Key::SelectDown => self.select(false),
            Key::Enter => self.enter(),
        }
    }

    /// The link gave up on the card's answer: `11     0000 CCCC`.  What is still owed comes
    /// late and is dropped: the whole answer, or only its second half when the first came.
    fn answer_late(&mut self) {
        let second = matches!(self.waiting, Waiting::Data { second: true, .. });
        self.waiting = Waiting::Nothing;
        self.blank_until = 0;
        self.data_open = false;
        self.panel_code = Some(*b"CCCC");
        self.late += 1;
        self.late_answer = if second { 2 } else { 1 };
        self.show_panel_code(*b"CCCC");
    }

    /// One tick of the panel's timer.
    pub fn tick(&mut self) {
        self.ticks += 1;
        let t = self.ticks;
        if t == COLD_SHOWS && !self.power && self.coming_on.is_none() {
            self.kept[0] |= 0x80;
            self.function = 1;
            self.show_selected();
        }
        if let Some(since) = self.coming_on {
            let age = t - since;
            if age == ON_SHOWS {
                self.show_panel_code(*b"FFFF");
            }
            if age == ON_POWER {
                self.power = true;
                self.show_selected();
            }
            if age >= ON_LINK {
                self.link_open = true;
                self.coming_on = None;
            }
            self.closed = None;
            return;
        }
        match self.waiting {
            Waiting::Data { by, .. } | Waiting::Service { by } if t > by => self.answer_late(),
            _ => {}
        }
        // the keys: one closed on two ticks in a row is a press; a held Select repeats
        let scanning = t >= self.deaf_until && t >= self.blank_until && !matches!(self.waiting, Waiting::Data { .. } | Waiting::Service { .. });
        let key = if scanning || (self.key == Some(Key::DelayedOff) && self.power) { self.key } else { None };
        self.closed = match (key, self.closed) {
            (None, _) => None,
            (Some(k), Some((was, n))) if was == k => Some((k, n + 1)),
            (Some(k), _) => Some((k, 1)),
        };
        if let Some((k, n)) = self.closed {
            // the following repeats come every REPEAT_NEXT hundredths of a tick
            let held = n.saturating_sub(2);
            let after = held.saturating_sub(REPEAT_FIRST);
            let repeats = matches!(k, Key::SelectUp | Key::SelectDown) && held >= REPEAT_FIRST && (after == 0 || after * 100 / REPEAT_NEXT != (after - 1) * 100 / REPEAT_NEXT);
            if n == 2 || repeats {
                self.key_event(k);
            }
        }
    }

    /// A frame from the card.
    pub fn frame(&mut self, f: [u8; 4]) -> Result<Taken, NotProvided> {
        if !self.ready_for_card() {
            return Ok(Taken::Lost);
        }
        let no = |what| Err(NotProvided { what, frame: Some(f) });
        match f {
            [0x02, ..] => {
                let flags = if self.prompt { 0x80 } else { 0 } | if self.limits != [0; 3] { 0x40 } else { 0 } | if self.ipl_pending { 0x20 } else { 0 };
                Ok(Taken::Reply([0xF2, self.keylock_code(), self.kept[1], flags]))
            }
            [0x03, 0, 0, 0] => Ok(Taken::Reply([0xF3, self.limits[0], self.limits[1], self.limits[2]])),
            [0x03, a, b, c] => {
                if !(a == 0 || (12..=19).contains(&a)) || !(b == 0 || (20..=49).contains(&b)) || !(c == 0 || (50..=99).contains(&c)) {
                    return no("function limits outside 12-19, 20-49 and 50-99");
                }
                self.limits = [a, b, c];
                // a function past 04 other than 11 does not stay selected
                if self.function > 4 && self.function != 11 {
                    self.back_to_01();
                }
                Ok(Taken::Ended)
            }
            [0x04, 0x80 | 0x84 | 0x88, ..] => {
                self.power_off();
                Ok(Taken::Ended)
            }
            [0x04, how @ (0x00 | 0x08), ..] => {
                if how & 0x08 != 0 {
                    self.kept[0] |= 0x10;
                }
                Ok(Taken::Reply([0xF4, 0x02, self.kept[0] & 0x7F, 0]))
            }
            [0x04, ..] => no("this power request of the card's"),
            [0x00, 0x08, ..] => {
                self.reports = true;
                self.touched = false;
                self.data_open = false;
                self.back_to_01();
                Ok(Taken::Ended)
            }
            [0x00, 0x40, ..] => {
                self.ipl_pending = false;
                Ok(Taken::Ended)
            }
            [0x00, 0x80, ..] => {
                if self.waiting == Waiting::PowerOff {
                    self.power_off();
                } else {
                    self.ipl_pending = true;
                    self.back_to_01();
                }
                Ok(Taken::Ended)
            }
            [0x00, 0x20, ..] => {
                if self.waiting == Waiting::PowerOff {
                    self.power_off();
                } else {
                    self.lamps = [false; 2];
                    self.limits = [0; 3];
                    self.ipl_pending = true;
                    self.reports = false;
                    self.touched = false;
                    self.data_open = false;
                    self.back_to_01();
                }
                Ok(Taken::Ended)
            }
            [0x00, 0x10, which, to] => {
                let on = match to {
                    0x0F => true,
                    0xF0 => false,
                    _ => return no("this lamp frame"),
                };
                match which {
                    0x00 => self.lamps[0] = on,
                    0x01 => self.lamps[1] = on,
                    0xF0 => self.lamps = [on; 2],
                    _ => return no("this lamp frame"),
                }
                Ok(Taken::Ended)
            }
            [0x00, 0x02 | 0x04, ..] => Ok(Taken::Reply(f)),
            [0x00, ..] => no("this panel control frame"),
            // the answer to an Enter the panel gave up on (CCCC), come late: taken and dropped,
            // so a slow card does not end the run (what the firmware does with it is not known)
            [0x01, 0x01 | 0xF0, ..] if self.late_answer == 1 && self.waiting == Waiting::Nothing => {
                self.late_answer = if f[1] == 0x01 { 2 } else { 0 };
                Ok(Taken::Ended)
            }
            [0x01, 0x02, ..] if self.late_answer == 2 && self.waiting == Waiting::Nothing => {
                self.late_answer = 0;
                Ok(Taken::Ended)
            }
            // the firmware takes function data after any Enter that asked the card (0x06CC):
            // a service function the card attempts answers 0000 0000
            [0x01, 0x01, h, l] => match self.waiting {
                Waiting::Data { second: false, .. } | Waiting::Service { .. } => {
                    self.shown[7..11].copy_from_slice(&[hex(h >> 4), hex(h), hex(l >> 4), hex(l)]);
                    self.waiting = Waiting::Data { second: true, by: self.ticks + ANSWER };
                    Ok(Taken::Ended)
                }
                _ => no("function data the operator did not ask for"),
            },
            [0x01, 0x02, h, l] if matches!(self.waiting, Waiting::Data { second: true, .. }) => {
                self.shown[12..16].copy_from_slice(&[hex(h >> 4), hex(h), hex(l >> 4), hex(l)]);
                self.waiting = Waiting::Nothing;
                Ok(Taken::Ended)
            }
            [0x01, 0x02, t @ 0..=0x0F, 0] => {
                self.kept[1] = t;
                if self.function == 1 && self.choosing.is_none() && !self.lamp_test {
                    self.show_selected();
                }
                Ok(Taken::Ended)
            }
            [0x01, 0xF0, more @ (0x00 | 0xFF), 0] if matches!(self.waiting, Waiting::Service { .. }) => {
                self.waiting = Waiting::Nothing;
                if more == 0xFF {
                    self.prompt = true;
                    self.substitute = None;
                    self.show_function(self.function);
                    self.show_substitute();
                } else {
                    self.shown[7..11].copy_from_slice(b"FFFF");
                }
                Ok(Taken::Ended)
            }
            [0x01, ..] => no("this function frame of the card's"),
            [0x05..=0xFF, ..] => {
                self.code = Some(f);
                self.panel_code = None;
                self.data_open = true;
                if self.reports || !self.touched {
                    self.function = 11;
                    self.choosing = None;
                    self.lamp_test = false;
                    self.prompt = false;
                    self.substitute = None;
                    self.show_data(11, f);
                } else if self.prompt {
                    self.prompt = false;
                    self.substitute = None;
                    self.show_function(self.function);
                }
                Ok(Taken::Ended)
            }
        }
    }

    fn back_to_01(&mut self) {
        self.function = 1;
        self.choosing = None;
        self.lamp_test = false;
        self.prompt = false;
        self.substitute = None;
        self.show_selected();
    }

    /// The IPL type put into the kept byte's bits 0-1; the byte before and after.
    pub fn hold_ipl_type(&mut self, ipl_type: u8) -> (u8, u8) {
        let before = self.kept[1];
        self.set_kept([self.kept[0], (before & !3) | (ipl_type & 3)]);
        (before, self.kept[1])
    }

    pub fn save(&self, w: &mut Writer) {
        w.put(&(self.ticks, self.power, self.link_open, self.coming_on, self.deaf_until));
        w.put(&(self.keylock as u8, self.key.map(|k| k as u8), self.closed.map(|(k, n)| (k as u8, n))));
        w.put(&(self.function, self.choosing, self.stepped, self.prompt, self.substitute));
        w.put(&(self.limits, self.ipl_pending, self.reports, self.code, self.lamp_test, self.lamps));
        w.put(&(self.panel_code, self.data_open, self.touched, self.late));
        let waiting: (u8, bool, u64) = match self.waiting {
            Waiting::Nothing => (0, false, 0),
            Waiting::Data { second, by } => (1, second, by),
            Waiting::Service { by } => (2, false, by),
            Waiting::PowerOff => (3, false, 0),
        };
        w.put(&(waiting, self.blank_until, self.kept, self.shown, self.unsent));
        w.put(&self.out.iter().copied().collect::<Vec<[u8; 4]>>());
        w.put(&self.late_answer);
    }

    pub fn load(&mut self, r: &mut Reader) -> Result<(), StateError> {
        const KEYS: [Key; 5] = [Key::SelectDown, Key::SelectUp, Key::Enter, Key::DelayedOff, Key::PowerOn];
        const LOCKS: [Keylock; 4] = [Keylock::Secure, Keylock::Manual, Keylock::Normal, Keylock::Auto];
        (self.ticks, self.power, self.link_open, self.coming_on, self.deaf_until) = r.get()?;
        let (keylock, key, closed): (u8, Option<u8>, Option<(u8, u64)>) = r.get()?;
        let a_key = |k: u8, r: &Reader| KEYS.get(usize::from(k)).copied().ok_or_else(|| r.error("not a key"));
        self.keylock = *LOCKS.get(usize::from(keylock)).ok_or_else(|| r.error("not a keylock position"))?;
        self.key = key.map(|k| a_key(k, r)).transpose()?;
        self.closed = closed.map(|(k, n)| a_key(k, r).map(|k| (k, n))).transpose()?;
        (self.function, self.choosing, self.stepped, self.prompt, self.substitute) = r.get()?;
        (self.limits, self.ipl_pending, self.reports, self.code, self.lamp_test, self.lamps) = r.get()?;
        (self.panel_code, self.data_open, self.touched, self.late) = r.get()?;
        let waiting: (u8, bool, u64);
        (waiting, self.blank_until, self.kept, self.shown, self.unsent) = r.get()?;
        self.waiting = match waiting {
            (0, ..) => Waiting::Nothing,
            (1, second, by) => Waiting::Data { second, by },
            (2, _, by) => Waiting::Service { by },
            (3, ..) => Waiting::PowerOff,
            _ => return Err(r.error("not a wait of the panel's")),
        };
        self.out = r.get::<Vec<[u8; 4]>>()?.into();
        self.late_answer = r.get()?;
        self.stop = None;
        Ok(())
    }
}

impl Default for State {
    fn default() -> State {
        State::new()
    }
}

#[cfg(test)]
mod tests;
