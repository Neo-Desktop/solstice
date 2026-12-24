//! The stand-in panel, worked as the card and the operator work it: through [`Panel`]'s link
//! registers, keys and keylock.

use crate::panel::{cycles_ns, Key, Keylock, Panel, PanelStop, FIFO, STATUS};
use crate::Time;

/// A panel on the bench: the card's part played by the test.
struct Bench {
    p: Panel,
    /// The panel's machine cycles (the stand-in's times are its timer's ticks, so the bench
    /// counts what the panel counts: a thousand cycles is 1.63 ms on its crystal).
    t: u64,
    /// The frames the panel sent, in order.
    from_panel: Vec<[u8; 4]>,
    stop: Option<PanelStop>,
}

impl Bench {
    fn new() -> Bench {
        Bench { p: Panel::stand_in(), t: 0, from_panel: Vec::new(), stop: None }
    }

    /// The panel with the system's power on and the link open: the keylock at `keylock`,
    /// Power On pressed once the cold start is over.
    fn powered(keylock: Keylock) -> Bench {
        let mut b = Bench::new();
        b.kc(2_000);
        b.p.set_keylock(keylock);
        b.key(Key::PowerOn);
        b.kc(1_000);
        assert!(b.p.ready_for_card(), "the panel is ready for the card a million cycles after Power On");
        b
    }

    /// The panel powered and the card's start-up frames behind it: the IPL complete, the
    /// service functions open to 26, a reference code standing.
    fn running(keylock: Keylock) -> Bench {
        let mut b = Bench::powered(keylock);
        for f in [[0x00, 0x08, 0, 0], [0x03, 0x00, 0x1A, 0x00], [0x00, 0x40, 0, 0], [0xC6, 0x00, 0x40, 0x14]] {
            b.send(f);
        }
        b
    }

    /// Run the bench `k` thousand machine cycles on.
    fn kc(&mut self, k: u64) {
        let end = self.t + k * 1000;
        while self.t < end && self.stop.is_none() {
            self.t += 250;
            let now = Time::from_ns(cycles_ns(self.t));
            if let Err(stop) = self.p.run_to(now) {
                self.stop = Some(stop);
                return;
            }
            if self.p.read(STATUS, now).unwrap() & 0x80 != 0 {
                let f: Vec<u8> = (0..4).map(|_| self.p.read(FIFO, now).unwrap()).collect();
                self.from_panel.push([f[0], f[1], f[2], f[3]]);
            }
        }
    }

    /// A press of a tenth of a second, and the rest of 0.4 s.
    fn key(&mut self, key: Key) {
        self.p.press(key);
        self.kc(100);
        self.p.release(key);
        self.kc(300);
    }

    fn keys(&mut self, key: Key, times: usize) -> Vec<String> {
        (0..times)
            .map(|_| {
                self.key(key);
                self.function()
            })
            .collect()
    }

    /// The card sends a frame once the link is free, and 20 ms pass.
    fn send(&mut self, frame: [u8; 4]) {
        let now = Time::from_ns(cycles_ns(self.t));
        assert_eq!(self.p.read(STATUS, now).unwrap() & 1, 0, "the link is free for {frame:02X?}");
        for b in frame {
            self.p.write(FIFO, b, now).unwrap();
        }
        self.kc(20);
    }

    /// The panel's answer to a frame of the card's.
    fn ask(&mut self, frame: [u8; 4]) -> [u8; 4] {
        let before = self.from_panel.len();
        self.send(frame);
        assert_eq!(self.from_panel.len(), before + 1, "one answer to {frame:02X?}");
        self.from_panel[before]
    }

    fn shown(&self) -> String {
        self.p.display()
    }

    /// The display's first two characters.
    fn function(&self) -> String {
        self.shown()[..2].to_string()
    }
}

#[test]
fn the_panel_comes_up_on_standby_power_and_power_on_brings_the_system_up() {
    let mut b = Bench::new();
    assert_eq!(b.shown(), "11     0000 FFFF");
    b.kc(150);
    assert_eq!(b.shown(), "01       A      ");
    // a key in the cold start is not seen
    b.key(Key::PowerOn);
    assert!(!b.p.system_power());
    b.kc(1_600);
    b.p.set_keylock(Keylock::Manual);
    b.p.press(Key::PowerOn);
    b.kc(100);
    b.p.release(Key::PowerOn);
    assert!(!b.p.system_power(), "the power follows the key some ticks later");
    b.kc(60);
    assert!(b.p.system_power() && !b.p.ready_for_card());
    assert_eq!(b.p.kept_memory(), [0x88, 0x00]);
    b.kc(900);
    assert!(b.p.ready_for_card());
    assert_eq!(b.ask([0x02, 0, 0, 0]), [0xF2, 0x02, 0x00, 0x20], "Manual, type A, the IPL not complete");
    assert_eq!(b.ask([0x04, 0, 0, 0]), [0xF4, 0x02, 0x08, 0x00], "came on by the Power On key");
}

#[test]
fn power_on_is_refused_with_the_keylock_in_auto_or_secure() {
    for keylock in [Keylock::Auto, Keylock::Secure] {
        let mut b = Bench::new();
        b.kc(2_000);
        b.p.set_keylock(keylock);
        b.key(Key::PowerOn);
        b.kc(1_000);
        assert!(!b.p.system_power());
        assert_eq!(b.shown(), "11     0000 AADD", "{keylock:?}");
    }
}

#[test]
fn the_cards_frames_are_taken_and_answered() {
    let mut b = Bench::powered(Keylock::Normal);
    b.send([0xC1, 0x00, 0xB1, 0x22]);
    assert_eq!(b.shown(), "11     C100 B122", "a reference code shows as function 11");
    b.send([0x00, 0x08, 0, 0]);
    assert_eq!(b.shown(), "01       A      ");
    b.send([0x03, 0x00, 0x1A, 0x00]);
    assert_eq!(b.ask([0x02, 0, 0, 0]), [0xF2, 0x04, 0x00, 0x60], "Normal; limits given; the IPL not complete");
    b.send([0x00, 0x40, 0, 0]);
    assert_eq!(b.ask([0x02, 0, 0, 0]), [0xF2, 0x04, 0x00, 0x40]);
    b.send([0x01, 0x02, 0x04, 0x00]);
    assert_eq!(b.p.kept_memory(), [0x88, 0x04], "the card sets the IPL type byte");
    assert_eq!(b.ask([0x02, 0, 0, 0]), [0xF2, 0x04, 0x04, 0x40]);
    assert_eq!(b.ask([0x04, 0x08, 0, 0]), [0xF4, 0x02, 0x18, 0x00]);
    assert_eq!(b.p.kept_memory()[0], 0x98);
    assert_eq!(b.ask([0x03, 0, 0, 0]), [0xF3, 0x00, 0x1A, 0x00], "the limits, asked for");
    assert_eq!(b.ask([0x00, 0x02, 0xFF, 0x13]), [0x00, 0x02, 0xFF, 0x13], "the link test is echoed");
    b.send([0x00, 0x10, 0x00, 0x0F]);
    b.send([0x00, 0x10, 0x01, 0x0F]);
    b.send([0x00, 0x20, 0, 0]);
    assert_eq!(b.ask([0x03, 0, 0, 0]), [0xF3, 0, 0, 0], "00 20 drops the limits");
    assert_eq!(b.ask([0x02, 0, 0, 0]), [0xF2, 0x04, 0x04, 0x20], "and the IPL is not complete again");
    assert!(b.stop.is_none());
}

#[test]
fn the_cards_power_off_drops_the_power_and_the_panel_takes_no_power_on_for_a_while() {
    let mut b = Bench::running(Keylock::Normal);
    b.send([0x04, 0x08, 0, 0]);
    b.send([0xD1, 0x00, 0x80, 0x00]);
    b.send([0x04, 0x80, 0, 0]);
    assert!(!b.p.system_power() && !b.p.ready_for_card());
    assert_eq!(b.p.kept_memory()[0], 0x90, "how it came on is forgotten; the card's bit stays");
    assert_eq!(b.shown(), "01       A      ");
    b.key(Key::PowerOn);
    b.kc(1_000);
    assert!(!b.p.system_power(), "no power on in the 24.5 s after a power off");
    b.kc(24_000);
    b.key(Key::PowerOn);
    b.kc(1_000);
    assert!(b.p.ready_for_card());
    assert_eq!(b.ask([0x04, 0, 0, 0]), [0xF4, 0x02, 0x18, 0x00]);
}

#[test]
fn select_offers_the_functions_the_keylock_and_the_cards_limits_allow() {
    // before the IPL is complete: the panel's own, 03 with the power on
    let mut b = Bench::powered(Keylock::Manual);
    assert_eq!(b.keys(Key::SelectUp, 5), ["02", "03", "04", "01", "02"]);
    assert_eq!(b.keys(Key::SelectDown, 2), ["01", "04"]);
    // the IPL complete, service functions to 26, a reference code standing
    let mut b = Bench::running(Keylock::Manual);
    assert_eq!(b.shown(), "11     C600 4014");
    assert_eq!(b.keys(Key::SelectUp, 12), ["20", "21", "22", "23", "24", "25", "26", "01", "02", "03", "04", "11"]);
    assert_eq!(b.keys(Key::SelectDown, 3), ["04", "03", "02"]);
    assert_eq!(b.keys(Key::SelectDown, 3), ["01", "26", "25"]);
    // Normal: 01, 04 and 11 only
    b.p.set_keylock(Keylock::Normal);
    assert_eq!(b.keys(Key::SelectUp, 4), ["01", "04", "11", "01"]);
    assert_eq!(b.keys(Key::SelectDown, 3), ["11", "04", "01"]);
    // the data functions open with their limit
    b.p.set_keylock(Keylock::Manual);
    b.send([0x03, 0x0D, 0x1A, 0x34]);
    assert_eq!(b.keys(Key::SelectUp, 7), ["02", "03", "04", "11", "12", "13", "20"]);
    assert_eq!(b.keys(Key::SelectDown, 4), ["13", "12", "11", "04"]);
    assert_eq!(b.keys(Key::SelectDown, 6), ["03", "02", "01", "52", "51", "50"]);
    assert_eq!(b.keys(Key::SelectDown, 1), ["26"]);
    // a function past 04 other than 11 does not stay selected over new limits
    b.send([0x03, 0x0D, 0x1A, 0x00]);
    assert_eq!(b.shown(), "01       A      ");
    // limits outside their ranges are not the panel's
    b.send([0x03, 0x0B, 0x00, 0x00]);
    assert!(matches!(b.stop, Some(PanelStop::StandIn(n)) if n.frame == Some([0x03, 0x0B, 0, 0])));
}

#[test]
fn a_held_select_key_repeats() {
    let mut b = Bench::running(Keylock::Manual);
    b.p.press(Key::SelectUp);
    b.kc(300);
    assert_eq!(b.function(), "20", "one step before the first repeat");
    b.kc(700);
    b.p.release(Key::SelectUp);
    assert_eq!(b.function(), "25", "the first repeat after 16 ticks, then one every 6");
}

#[test]
fn enter_shows_asks_the_card_or_tests_the_lamps() {
    let mut b = Bench::running(Keylock::Manual);
    b.send([0x03, 0x0D, 0x1A, 0x00]);
    // 11: the reference code again, after the blank
    b.p.press(Key::Enter);
    b.kc(80);
    assert_eq!(b.shown(), "                ");
    b.p.release(Key::Enter);
    b.kc(200);
    assert_eq!(b.shown(), "11     C600 4014");
    // 12: asked of the card, its two answers the data
    b.key(Key::SelectUp);
    b.p.press(Key::Enter);
    b.kc(50);
    assert_eq!(b.from_panel.last(), Some(&[0x01, 0x0C, 0, 0]));
    b.send([0x01, 0x01, 0x12, 0x34]);
    b.send([0x01, 0x02, 0x56, 0x78]);
    b.p.release(Key::Enter);
    b.kc(200);
    assert_eq!(b.shown(), "12     1234 5678");
    // 20: passed to the card
    b.keys(Key::SelectUp, 2);
    b.p.press(Key::Enter);
    b.kc(50);
    assert_eq!(b.from_panel.last(), Some(&[0xF1, 0x14, 0, 0]));
    b.send([0x01, 0xF0, 0x00, 0x00]);
    b.p.release(Key::Enter);
    b.kc(200);
    assert_eq!(b.shown(), "20     FFFF     ");
    // 20 again, answered as a function the card attempts: its data
    b.p.press(Key::Enter);
    b.kc(50);
    b.send([0x01, 0x01, 0x00, 0x00]);
    b.send([0x01, 0x02, 0x00, 0x00]);
    b.p.release(Key::Enter);
    b.kc(200);
    assert_eq!(b.shown(), "20     0000 0000");
    // 21: the card wants substitute data, Select keys it, Enter sends it
    b.key(Key::SelectUp);
    b.p.press(Key::Enter);
    b.kc(50);
    b.send([0x01, 0xF0, 0xFF, 0x00]);
    b.p.release(Key::Enter);
    b.kc(200);
    assert_eq!(b.shown(), "21**            ");
    assert_eq!(b.ask([0x02, 0, 0, 0])[3], 0xC0, "substitute data is being keyed");
    b.keys(Key::SelectUp, 3);
    assert_eq!(b.shown(), "2102            ");
    b.p.press(Key::Enter);
    b.kc(50);
    assert_eq!(b.from_panel.last(), Some(&[0xF1, 0x15, 0x02, 0x80]));
    b.send([0x01, 0xF0, 0x00, 0x00]);
    b.p.release(Key::Enter);
    b.kc(200);
    assert_eq!(b.shown(), "2102   FFFF     ");
    // 04: the lamp test, until Select
    b.send([0x00, 0x08, 0, 0]);
    b.keys(Key::SelectUp, 3);
    b.key(Key::Enter);
    assert_eq!(b.p.display(), "????   ???? ????", "every cell of the function and data fields lit");
    b.key(Key::SelectDown);
    assert_eq!(b.function(), "03");
    assert!(b.stop.is_none());
}

#[test]
fn an_answer_that_does_not_come_in_two_ticks_shows_cccc() {
    let mut b = Bench::running(Keylock::Manual);
    b.send([0x03, 0x0D, 0x1A, 0x00]);
    b.key(Key::SelectUp);
    b.key(Key::Enter);
    assert_eq!(b.from_panel.last(), Some(&[0x01, 0x0C, 0, 0]));
    assert_eq!(b.shown(), "11     0000 CCCC");
    assert_eq!(b.p.take_late(), 1);
    // the data functions are closed until the card's next reference code
    let frames = b.from_panel.len();
    b.key(Key::Enter);
    assert_eq!((b.from_panel.len(), b.shown().as_str()), (frames, "11     0000 CCCC"), "Enter asks nothing more");
    // the card's answer, come late: taken and dropped, the run goes on
    b.send([0x01, 0x01, 0x12, 0x34]);
    b.send([0x01, 0x02, 0x56, 0x78]);
    assert!(b.stop.is_none(), "{:?}", b.stop);
    assert_eq!(b.shown(), "11     0000 CCCC");
    assert_eq!(b.keys(Key::SelectUp, 1), ["20"]);
    b.send([0xC6, 0x00, 0x40, 0x15]);
    assert_eq!(b.shown(), "11     C600 4015");
    assert_eq!(b.keys(Key::SelectUp, 1), ["12"]);
}

#[test]
fn function_02_selects_the_ipl_type_by_keys() {
    let mut b = Bench::new();
    b.kc(2_000);
    b.p.set_keylock(Keylock::Manual);
    assert_eq!(b.keys(Key::SelectUp, 1), ["02"]);
    b.key(Key::Enter);
    assert_eq!(b.shown(), "02       A      ");
    b.keys(Key::SelectUp, 3);
    assert_eq!(b.shown(), "02       D      ");
    b.key(Key::SelectDown);
    b.key(Key::SelectUp);
    b.key(Key::Enter);
    assert_eq!((b.shown().as_str(), b.p.kept_memory()[1], b.p.held_ipl_type()), ("02              ", 0x0B, 3));
    b.key(Key::SelectDown);
    b.key(Key::Enter);
    assert_eq!(b.shown(), "01       D      ");
    // the type goes to the card with the power on
    b.key(Key::PowerOn);
    b.kc(1_000);
    assert_eq!(b.ask([0x02, 0, 0, 0]), [0xF2, 0x02, 0x0B, 0x20]);
    // in Normal function 02 is not the operator's: Enter on it goes back to 01
    b.key(Key::SelectUp);
    b.p.set_keylock(Keylock::Normal);
    b.key(Key::Enter);
    assert_eq!(b.shown(), "01              ");
    // the machine's shortcut for the keys
    assert_eq!(b.p.hold_ipl_type(1), (0x0B, 0x09));
}

#[test]
fn delayed_off_asks_the_card_in_manual_once_the_ipl_is_complete() {
    // before the IPL is complete the power goes at once
    let mut b = Bench::powered(Keylock::Manual);
    b.key(Key::DelayedOff);
    assert!(!b.p.system_power());
    assert_eq!(b.p.kept_memory()[0], 0x80);
    // the system up: ignored in Normal, asked of the card in Manual
    let mut b = Bench::running(Keylock::Normal);
    b.key(Key::DelayedOff);
    assert!(b.p.system_power() && b.from_panel.is_empty());
    b.p.set_keylock(Keylock::Manual);
    b.key(Key::DelayedOff);
    assert_eq!(b.from_panel, [[0x04, 0x22, 0x08, 0x00]]);
    assert_eq!(b.p.kept_memory()[0], 0x08);
    b.kc(2_000);
    assert!(b.p.system_power(), "the panel waits for the card's word");
    b.send([0x00, 0x80, 0, 0]);
    assert!(!b.p.system_power());
    assert_eq!(b.p.kept_memory()[0], 0x00);
}

#[test]
fn a_reference_code_leaves_the_display_to_an_operator_at_the_keys_until_the_card_says_00_08() {
    let mut b = Bench::powered(Keylock::Manual);
    b.keys(Key::SelectUp, 3);
    b.send([0xC1, 0x00, 0xB1, 0x22]);
    assert_eq!(b.shown(), "04              ", "the operator has the display");
    assert_eq!(b.keys(Key::SelectUp, 1), ["11"], "the code is kept under function 11");
    b.key(Key::Enter);
    assert_eq!(b.shown(), "11     C100 B122");
    b.send([0x00, 0x08, 0, 0]);
    b.keys(Key::SelectUp, 1);
    b.send([0xC1, 0x01, 0xB1, 0x11]);
    assert_eq!(b.shown(), "11     C101 B111", "after 00 08 a code always shows");
}

#[test]
fn what_the_stand_in_does_not_have_stops_and_names_itself() {
    let mut b = Bench::running(Keylock::Manual);
    b.send([0x04, 0x48, 0, 0]);
    assert!(matches!(b.stop, Some(PanelStop::StandIn(n)) if n.frame == Some([0x04, 0x48, 0, 0])), "{:?}", b.stop);
    let mut b = Bench::running(Keylock::Manual);
    b.send([0x00, 0x08, 0, 0]);
    b.keys(Key::SelectUp, 2);
    b.key(Key::Enter);
    assert!(matches!(b.stop, Some(PanelStop::StandIn(n)) if n.frame.is_none() && n.what.contains("function 03")), "{:?}", b.stop);
}

#[test]
fn a_snapshot_goes_on_where_it_was_taken_and_is_the_stand_ins_alone() {
    let mut b = Bench::running(Keylock::Manual);
    b.send([0x03, 0x0D, 0x1A, 0x00]);
    b.key(Key::SelectUp);
    b.p.press(Key::Enter);
    b.kc(30);
    let mut w = solstice_formats::state::Writer::new();
    b.p.save(&mut w);
    let state = w.into_bytes();
    let mut other = Bench::new();
    let mut r = solstice_formats::state::Reader::new(&state, "the panel");
    other.p.load(&mut r).unwrap();
    other.t = b.t;
    for bench in [&mut b, &mut other] {
        bench.send([0x01, 0x01, 0x12, 0x34]);
        bench.send([0x01, 0x02, 0x56, 0x78]);
        bench.p.release(Key::Enter);
        bench.kc(200);
        assert_eq!(bench.shown(), "12     1234 5678");
        assert_eq!(bench.keys(Key::SelectUp, 2), ["13", "20"]);
    }
    // a panel on firmware does not take the stand-in's state
    let mut firmware = Panel::new(&vec![0; crate::panel::ROM_LEN]).unwrap();
    let mut r = solstice_formats::state::Reader::new(&state, "the panel");
    assert!(firmware.load(&mut r).is_err());
}
