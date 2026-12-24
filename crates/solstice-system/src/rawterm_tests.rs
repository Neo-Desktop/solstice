use super::*;
use solstice_devices::twinax_station::lookup;

fn mac() -> Decoder {
    Decoder::new(Keymap::named("mac").unwrap())
}

fn keys(d: &mut Decoder, bytes: &[u8]) -> Vec<Vec<u8>> {
    d.feed(bytes)
        .into_iter()
        .map(|i| match i {
            Input::Key(k) => k,
            Input::Click(..) => panic!("a click"),
        })
        .collect()
}

#[test]
fn the_shipped_keymaps_parse_and_every_line_names_known_keys() {
    let m = Keymap::named("mac").unwrap();
    let p = Keymap::named("pc").unwrap();
    assert!(m.entries.len() > 70, "{}", m.entries.len());
    assert!(p.entries.iter().any(|(_, _, k)| k == "insert"));
    assert!(Keymap::parse("[keys]\n\"Return\" = \"warp\"\n").unwrap_err().contains("warp"));
    assert!(Keymap::parse("[keys]\n\"Hyper-Q\" = \"enter\"\n").unwrap_err().contains("Hyper-Q"));
}

#[test]
fn the_mac_map_presses_the_station_keys_its_file_names() {
    let mut d = mac();
    assert_eq!(keys(&mut d, b"\r"), [vec![0x58]], "Return = Enter");
    assert_eq!(keys(&mut d, b"\x1b\r"), [vec![0x5A]], "Option-Return = Field Exit");
    assert_eq!(keys(&mut d, b"\x1b\x1b"), [vec![0x08]], "Esc Esc = Attn");
    assert_eq!(keys(&mut d, b"\x1br"), [vec![0x11]], "Option-r = Reset");
    assert_eq!(keys(&mut d, b"\x1b1"), [vec![0x07]], "Option-1 = F1");
    assert_eq!(keys(&mut d, b"\x1b!"), [vec![0x12, 0x07, 0x92]], "Option-! = F13 = Shift F1");
    assert_eq!(keys(&mut d, b"\x1bOP"), [vec![0x07]], "F1");
    assert_eq!(keys(&mut d, b"\x1b[1;2P"), [vec![0x12, 0x07, 0x92]], "Shift-F1 = F13");
    assert_eq!(keys(&mut d, b"\x1b[24;2~"), [vec![0x12, 0x5E, 0x92]], "Shift-F12 = F24");
    assert_eq!(keys(&mut d, b"\x1bs"), [vec![0x19, 0x57, 0x99]], "Sys Req = ALT Print");
    assert_eq!(keys(&mut d, b"\x7f"), [vec![0x66]], "Delete = Backspace");
    assert_eq!(keys(&mut d, b"\x1b[3~"), [vec![0x64]], "fn-Delete = Delete");
    assert_eq!(keys(&mut d, b"\t\x1b[Z"), [vec![0x0D], vec![0x12, 0x0D, 0x92]]);
}

#[test]
fn typed_characters_press_their_keys_at_us_positions() {
    let mut d = mac();
    assert_eq!(keys(&mut d, b"aA 1!"), [vec![0x1C], vec![0x12, 0x1C, 0x92], vec![0x29], vec![0x16], vec![0x12, 0x16, 0x92]]);
    assert_eq!(char_key('?'), Some(vec![0x12, 0x4A, 0x92]));
    assert_eq!(char_key('é'), None);
}

#[test]
fn a_sequence_split_over_two_reads_waits_for_its_end() {
    let mut d = mac();
    assert!(keys(&mut d, b"\x1b").is_empty());
    assert!(keys(&mut d, b"[").is_empty());
    assert_eq!(keys(&mut d, b"Ax"), [vec![0x63], vec![0x22]], "Up, then x");
    assert_eq!(keys(&mut d, b"\x1b[99~q"), [vec![0x15]], "an escape sequence nobody names is skipped whole");
}

#[test]
fn a_mouse_press_is_a_click_at_its_row_and_column() {
    let mut d = mac();
    assert_eq!(d.feed(b"\x1b[<0;12;26M\x1b[<0;12;26m"), [Input::Click(26, 12)], "the release is not a click");
    let bar = key_bar_layout();
    assert_eq!(bar[0], (1, 4, "attn"), "'Attn'");
    assert_eq!(bar.iter().find(|(a, b, _)| (*a..=*b).contains(&8)).map(|c| c.2), Some("sys-req"));
    assert_eq!(bar.iter().find(|(a, b, _)| (*a..=*b).contains(&5)), None, "the gap after Attn presses nothing");
    assert!(bar.last().unwrap().1 <= 80, "the key bar fits an 80-column screen: {bar:?}");
}

#[test]
fn the_status_line_names_the_indicators_that_are_on() {
    assert_eq!(status_text(0, false), "");
    assert_eq!(status_text(0, true), "\u{25A0}", "System Available");
    assert_eq!(status_text(indicator::INPUT_INHIBITED | indicator::INSERT, true), "\u{25A0}  \u{2715}  Insert");
    assert_eq!(status_text(indicator::MESSAGE_WAITING, false), "\u{2709}");
    let three = indicator::INPUT_INHIBITED | indicator::INSERT | indicator::MESSAGE_WAITING;
    assert_eq!(status_text(three, true), "\u{25A0}  \u{2715}  \u{2709}  Insert", "the glyphs, then the words");
}

fn station() -> Arc<Mutex<TwinaxStation>> {
    Arc::new(Mutex::new(TwinaxStation::new(lookup("3196", "A1").unwrap(), 0)))
}

#[test]
fn the_glass_draws_attributes_the_status_line_and_the_cursor() {
    let st = station();
    let mut d = Driver::new(Arc::clone(&st));
    for s in parse_script("attr 1 1 22\ntext 1 2 \"HI\"\nattr 1 4 27\ntext 1 5 \"secret\"\ncursor 2 3\nindicators 02").unwrap() {
        d.run(&s);
    }
    let g = render(&st.lock().unwrap(), false, true);
    assert!(g.contains("\x1b[0;40;32m \x1b[0;40;1;92mHI"), "the attribute a plain blank, high intensity after it: {g:?}");
    assert!(!g.contains("secret"), "no display");
    // a thin rule under the screen, then the status line in the screen's own colour: System
    // Available and the indicators at the left, the cursor's row/column at the right
    let rows: Vec<&str> = g.split("\r\n").collect();
    assert_eq!(rows.len(), 26, "24 rows, the rule, the status line");
    assert_eq!(rows[24], format!("{}\x1b[K", "\u{2500}".repeat(80)));
    let status = rows[25].split("\x1b[K").next().unwrap();
    assert!(status.starts_with(" \u{25A0}  \u{2715}") && status.ends_with("02/003 "), "{status:?}");
    assert_eq!(status.chars().count(), 80, "{status:?}");
    assert!(!rows[25].contains(";7m"), "not reverse video");
    assert!(g.ends_with("\x1b[2;3H\x1b[?25h"), "the cursor at row 2 column 3: {:?}", &g[g.len() - 20..]);
    assert!(!render(&st.lock().unwrap(), false, false).contains('\u{25A0}'), "no System Available");
    assert_eq!(status_row(&st.lock().unwrap()), 26);
    let bar = render(&st.lock().unwrap(), true, true);
    assert_eq!(bar.matches("\r\n").count(), 26, "the key bar on a row of its own");
    assert!(bar.contains("7mAttn\x1b[0;32;40m \x1b[0;32;40;7mSysRq"), "the key bar: its keys, a gap between them");
    let last = bar.rsplit("\r\n").next().unwrap();
    let shown: String = last.split('\x1b').map(|p| p.trim_start_matches(|c: char| c == '[' || c == ';' || c == '?' || c.is_ascii_digit()).get(1..).unwrap_or("")).collect();
    assert!(shown.chars().count() <= 80, "the key bar inside 80 columns: {shown:?}");
}

#[test]
fn a_script_names_its_bad_line() {
    assert!(parse_script("text 1 1 \"ok\"\nfrobnicate").unwrap_err().contains("line 2"));
    assert!(parse_script("text 0 1 \"x\"").is_err(), "rows count from 1");
    assert!(parse_script(DEMO).is_ok());
}

#[test]
fn the_driver_polls_keystrokes_and_lists_them_on_the_last_row() {
    let st = station();
    let polled = Mutex::new(Vec::new());
    let mut d = Driver::new(Arc::clone(&st));
    for s in parse_script(DEMO).unwrap() {
        d.run(&s);
    }
    assert_eq!(control_line(&st, &polled, "row 1"), " Solstice twinax station", "the attribute cell is a blank");
    assert_eq!(control_line(&st, &polled, "indicators"), "02");
    assert_eq!(control_line(&st, &polled, "cursor"), "8 2");
    assert_eq!(control_line(&st, &polled, "key 1C 58"), "ok");
    assert_eq!(d.poll(), Some(0x1C));
    assert_eq!(d.poll(), Some(0x58));
    assert_eq!(d.poll(), None);
    assert_eq!(control_line(&st, &polled, "row 24"), "Polled keys: 1C 58");
    assert_eq!(control_line(&st, &polled, "cursor"), "8 2", "the driver puts the cursor back");
    assert!(control_line(&st, &polled, "row 99").starts_with("error"));
}

#[test]
fn telnet_commands_are_taken_out_and_a_tn5250_client_is_refused() {
    let mut t = Telnet::default();
    let (bytes, ttype, will) = t.feed(&[b'a', IAC, WILL, TTYPE, b'\r', 0, b'b', IAC, IAC]);
    assert_eq!(bytes, [b'a', b'\r', b'b', IAC], "CR NUL is one Return; IAC IAC is a data byte");
    assert_eq!((ttype, will), (None, true));
    let mut sub = vec![IAC, SB, TTYPE, 0];
    sub.extend_from_slice(b"IBM-3477-FC");
    sub.extend_from_slice(&[IAC, SE]);
    let (_, ttype, _) = t.feed(&sub);
    assert_eq!(ttype.as_deref(), Some("IBM-3477-FC"));
    assert!(refusal("IBM-3477-FC").unwrap().contains("not a TN5250 client"));
    assert_eq!(refusal("xterm-256color"), None);
}

#[test]
fn a_plain_terminal_on_a_tn5250_station_is_told_in_one_line() {
    let l = crate::link::plain_terminal_refusal("xterm-256color", "IBM-3477-FC").unwrap();
    assert!(l.contains("IBM-3477-FC") && l.ends_with("\r\n") && l.matches("\r\n").count() == 1);
    assert_eq!(crate::link::plain_terminal_refusal("IBM-3179-2", "IBM-3477-FC"), None, "a 5250 client gets the panel");
}

#[test]
fn a_3179_2_draws_the_attributes_as_its_seven_colors() {
    let st = Arc::new(Mutex::new(TwinaxStation::new(lookup("3179", "2").unwrap(), 0)));
    let mut d = Driver::new(Arc::clone(&st));
    let script = "attr 1 1 28\ntext 1 2 \"RED\"\nattr 1 6 32\ntext 1 7 \"YEL\"\nattr 1 11 3a\ntext 1 12 \"BLU\"\nattr 1 16 2c\ntext 1 17 \"UND\"\nattr 1 21 2a\ntext 1 22 \"BLI\"\nattr 1 26 20";
    for s in parse_script(script).unwrap() {
        d.run(&s);
    }
    let g = render(&st.lock().unwrap(), false, true);
    assert!(g.contains("\x1b[0;40;91mRED"), "28 red: {g:?}");
    assert!(g.contains("\x1b[0;40;93mYEL"), "32 yellow");
    assert!(g.contains("\x1b[0;40;94mBLU"), "3A blue");
    assert!(g.contains("\x1b[0;40;91;4;58;5;12mUND"), "2C red, a blue underscore");
    assert!(g.contains("\x1b[0;40;91;5mBLI"), "2A red, blinking");
    // the same bytes on a 3196: 28 is blinking green, not red
    let mono = station();
    let mut d = Driver::new(Arc::clone(&mono));
    for s in parse_script(script).unwrap() {
        d.run(&s);
    }
    let g = render(&mono.lock().unwrap(), false, true);
    assert!(!g.contains(";91m") && g.contains("\x1b[0;40;32;5mRED"), "{g:?}");
}

#[test]
fn a_display_whose_bind_failed_is_served_at_the_next_try() {
    let key = 0x7E57_0001;
    let held = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let at = held.local_addr().unwrap().to_string();
    let map = Keymap::named("mac").unwrap();
    let serve = || serve_glass_once(key, "test display", std::slice::from_ref(&at), &map, solstice_wsc::glass::shared(key), None);
    assert!(serve().unwrap_err().contains("cannot listen"), "the port is taken");
    drop(held);
    assert_eq!(serve().unwrap().len(), 1, "not marked served by the failure: it listens now");
    assert!(serve().unwrap().is_empty(), "once served, not again");
}

/// The listener tells its clients' count as they come and go, from none.
#[test]
fn a_displays_terminal_listener_counts_its_clients() {
    let key = 0x7E57_0002;
    let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let at = free.local_addr().unwrap().to_string();
    drop(free);
    let seen = Arc::new(Mutex::new(Vec::new()));
    let tell: ClientCount = {
        let seen = Arc::clone(&seen);
        Arc::new(move |n| seen.lock().unwrap().push(n))
    };
    let map = Keymap::named("mac").unwrap();
    serve_glass_once(key, "test display", std::slice::from_ref(&at), &map, solstice_wsc::glass::shared(key), Some(tell)).unwrap();
    let wait_for = |want: &[usize]| {
        for _ in 0..200 {
            if seen.lock().unwrap().as_slice() == want {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("told {:?}, want {want:?}", seen.lock().unwrap());
    };
    wait_for(&[0]);
    let c = std::net::TcpStream::connect(&at).unwrap();
    wait_for(&[0, 1]);
    drop(c);
    wait_for(&[0, 1, 0]);
}

/// What a client never finishes is not kept without end: a subnegotiation, an escape sequence,
/// keys no controller polls.
#[test]
fn what_a_client_never_ends_is_bounded() {
    use std::io::Write;
    let mut t = Telnet::default();
    t.feed(&[IAC, SB, TTYPE, 0]);
    for _ in 0..100 {
        t.feed(&[b'x'; 4096]);
    }
    assert_eq!(t.sub.len(), crate::link::SUBNEGOTIATION_MAX);
    t.feed(&[IAC, SE]);
    assert_eq!(t.feed(b"a").0, b"a", "the operator's bytes again after it");

    for start in [&b"\x1b["[..], b"\x1b[<"] {
        let mut d = mac();
        d.feed(start);
        for _ in 0..100 {
            d.feed(&[b'1'; 100]);
            assert!(d.pending.len() <= SEQUENCE_MAX + 100);
        }
    }

    let key = 0x7E57_0004;
    let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let at = free.local_addr().unwrap().to_string();
    drop(free);
    let glass = solstice_wsc::glass::shared(key);
    serve_glass_once(key, "test display", std::slice::from_ref(&at), &Keymap::named("mac").unwrap(), Arc::clone(&glass), None).unwrap();
    let mut c = std::net::TcpStream::connect(&at).unwrap();
    c.write_all(&vec![b'a'; 4 * TYPEAHEAD_MAX]).unwrap();
    let waiting = || glass.lock().unwrap().keys.len();
    for _ in 0..500 {
        if waiting() >= TYPEAHEAD_MAX {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    std::thread::sleep(std::time::Duration::from_millis(300));
    assert!((TYPEAHEAD_MAX..TYPEAHEAD_MAX + 4096).contains(&waiting()), "{}", waiting());
}

/// A listener serves so many connections at once, and another when one of them goes.
#[test]
fn a_listener_past_its_connections_closes_the_next() {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let at = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        accept_each(&listener, |mut c| {
            let _ = c.write_all(b"!");
            let _ = c.read(&mut [0u8; 1]);
        })
    });
    let served = || {
        let mut c = std::net::TcpStream::connect(at).unwrap();
        let mut b = [0u8; 1];
        matches!(c.read(&mut b), Ok(1)).then_some(c)
    };
    let mut all: Vec<_> = (0..CONNECTIONS_MAX).map(|_| served().expect("a place")).collect();
    assert!(served().is_none(), "one too many");
    all.pop();
    assert!((0..200).any(|_| {
        std::thread::sleep(std::time::Duration::from_millis(10));
        served().is_some()
    }));
}

#[test]
fn a_window_size_report_asks_for_a_fresh_picture_and_is_no_key() {
    let mut t = Telnet::default();
    // WILL NAWS, then the size 132 x 27, then a key
    let (bytes, ttype, will) = t.feed(&[IAC, WILL, NAWS, IAC, SB, NAWS, 0, 132, 0, 27, IAC, SE, b'x']);
    assert_eq!((bytes.as_slice(), ttype, will), (&b"x"[..], None, false));
    assert!(std::mem::take(&mut t.resized), "the report is seen");
    // a terminal type is no size report
    t.feed(&[IAC, SB, TTYPE, 0, b'x', IAC, SE]);
    assert!(!t.resized);
}

#[test]
fn a_held_keys_repeat_is_lost_once_four_wait_and_typing_never_is() {
    use std::time::{Duration, Instant};
    let right = station_key("right").unwrap();
    let f = char_key('f').unwrap();
    let t0 = Instant::now();
    let at = |ms: u64| t0 + Duration::from_millis(ms);
    let one = |k: &Vec<u8>| vec![k.clone()];
    // held: the first four of a run are taken, the fifth on is lost while four wait
    let mut r = Repeats::default();
    let lost: Vec<bool> = (0..7).map(|i| r.lost(&one(&right), at(30 * i), 4, false)).collect();
    assert_eq!(lost, [false, false, false, false, true, true, true]);
    // the same run while the station has room: taken
    let mut r = Repeats::default();
    assert!((0..7).all(|i| !r.lost(&one(&right), at(30 * i), 3, false)));
    // "off", "1000": a key typed two or three times in a row is taken, however much waits
    let mut r = Repeats::default();
    for (i, k) in [char_key('o').unwrap(), f.clone(), f.clone()].iter().enumerate() {
        assert!(!r.lost(&one(k), at(30 * i as u64), 99, false));
    }
    let mut r = Repeats::default();
    for (i, k) in ['1', '0', '0', '0'].iter().map(|c| char_key(*c).unwrap()).enumerate() {
        assert!(!r.lost(&one(&k), at(30 * i as u64), 99, false));
    }
    // a paste the host split, its last key alone in the next read: one burst, taken
    let mut r = Repeats::default();
    for i in 0..4 {
        r.lost(&one(&f), at(30 * i), 99, false);
    }
    assert!(!r.lost(&[f.clone(), f.clone()], at(120), 99, false));
    assert!(!r.lost(&one(&f), at(121), 99, false));
    // key-bar clicks never repeat, and a click ends a run
    let mut r = Repeats::default();
    assert!((0..7).all(|i| !r.lost(&one(&right), at(30 * i), 99, true)));
    // several keys in one read are typing, never a repeat
    let mut r = Repeats::default();
    assert!((0..7).all(|i| !r.lost(&[f.clone(), f.clone()], at(30 * i), 99, false)));
}

/// Typed one key to a write, as a character-mode telnet client sends them, through a real
/// socket into a display's terminal while the card takes no keys: nothing typed is lost.
#[test]
fn keys_typed_one_to_a_write_all_reach_the_card() {
    use std::io::Write;
    let key = 0x7E57_0003;
    let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let at = free.local_addr().unwrap().to_string();
    drop(free);
    let glass = solstice_wsc::glass::shared(key);
    let map = Keymap::named("mac").unwrap();
    serve_glass_once(key, "test display", std::slice::from_ref(&at), &map, Arc::clone(&glass), None).unwrap();
    let mut c = std::net::TcpStream::connect(&at).unwrap();
    let typed = "signoff 1000";
    for ch in typed.bytes() {
        c.write_all(&[ch]).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(30));
    }
    let want: Vec<u8> = typed.chars().flat_map(|ch| char_key(ch).unwrap()).collect();
    for _ in 0..200 {
        if glass.lock().unwrap().keys.len() >= want.len() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(Vec::from(glass.lock().unwrap().keys.clone()), want);
}
