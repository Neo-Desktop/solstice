//! The operator against the machine's own console link, in this process: it is accepted as the
//! station, it sees what the link sends, and what it types arrives as the record a 5250
//! station's operator sends.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use solstice_devices::stations;
use solstice_formats::ebcdic;
use solstice_qa::operator::{Console, Key};
use solstice_system::link::{ConsoleLink, Handlers};

/// `SBA row col`, then a Start of Field: format word, attribute, length, and its data.
fn sf(row: u8, col: u8, ffw: u16, attr: u8, len: u16, data: &[u8]) -> Vec<u8> {
    let mut v = vec![0x11, row, col, 0x1d, (ffw >> 8) as u8, ffw as u8, attr];
    v.extend_from_slice(&len.to_be_bytes());
    v.extend_from_slice(data);
    v
}

fn text(row: u8, col: u8, s: &str) -> Vec<u8> {
    let mut v = vec![0x11, row, col];
    v.extend(ebcdic::cp037_encode(s).unwrap());
    v
}

/// A panel with a title, a user field, a hidden password field and a bypass field, and a
/// Read MDT Fields.
fn panel() -> Vec<u8> {
    let mut ds = vec![0x04, 0x40, 0x04, 0x11, 0x00, 0x18];
    ds.extend(text(1, 30, "Sign On"));
    ds.extend(text(6, 17, "User"));
    ds.extend(sf(6, 52, 0x4000, 0x24, 10, &[]));
    ds.extend(text(7, 17, "Password"));
    ds.extend(sf(7, 52, 0x4000, 0x27, 10, &[]));
    ds.extend(sf(9, 3, 0x6000, 0x27, 1, &[]));
    ds.extend_from_slice(&[0x04, 0x52, 0x00, 0x00]);
    ds
}

fn until(what: &str, mut ok: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !ok() {
        assert!(Instant::now() < deadline, "{what} never happened");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn the_operator_reads_the_panel_and_its_keys_arrive_as_a_stations_record() {
    let got: Arc<Mutex<Vec<Vec<u8>>>> = Arc::default();
    let sink = Arc::clone(&got);
    let handlers = Handlers {
        on_input: Some(Arc::new(move |rec: &[u8], _len| sink.lock().unwrap().push(rec.to_vec()))),
        log: Arc::new(|_line: &str| {}),
        ..Handlers::default()
    };
    let link = ConsoleLink::new(0, &[std::net::Ipv4Addr::LOCALHOST.into()], Some("IBM-3477-FC"), "the console", handlers, false);
    link.start().unwrap();
    link.station_bound();
    let addr = format!("127.0.0.1:{}", link.port()).parse().unwrap();
    let console = Console::connect(addr, stations::DEFAULT, None, Duration::from_secs(5)).unwrap();
    until("the client's attach", || link.clients() == 1);

    let before = console.snapshot().frame;
    link.send_panel(&panel(), Some(1));
    console.wait_frame(before, Duration::from_secs(10));
    let snap = console.snapshot();
    assert!(snap.armed, "a Read MDT Fields arms the read");
    assert!(snap.rows[0].contains("Sign On"), "{:?}", snap.rows);
    assert_eq!(snap.fields.len(), 2, "the bypass field is not one an operator types in: {:?}", snap.fields);
    assert_eq!((snap.fields[0].row, snap.fields[0].col, snap.fields[0].len), (6, 53, 10));
    assert!(snap.fields[1].hidden, "the password field is nondisplay");
    assert_eq!(snap.field_after("User"), Some(snap.fields[0]));

    let user = snap.field_after("User").unwrap();
    let pw = snap.field_after("Password").unwrap();
    console.press(Key::Enter, &[(user, "QSECOFR".into()), (pw, "PW".into())]).unwrap();
    assert!(!console.snapshot().armed, "a key sent disarms the read");
    until("the record's arrival", || !got.lock().unwrap().is_empty());
    let mut want = vec![7, 53, 0xf1, 0x11, 6, 53];
    want.extend(ebcdic::cp037_encode("QSECOFR").unwrap());
    want.extend_from_slice(&[0x11, 7, 53]);
    want.extend(ebcdic::cp037_encode("PW").unwrap());
    assert_eq!(got.lock().unwrap()[0], want);
    console.close();
    link.close();
}

#[test]
fn a_client_of_another_terminal_type_is_refused_and_shown_no_panel() {
    let link = ConsoleLink::new(0, &[std::net::Ipv4Addr::LOCALHOST.into()], Some("IBM-3477-FC"), "the console", Handlers { log: Arc::new(|_line: &str| {}), ..Handlers::default() }, false);
    link.start().unwrap();
    link.station_bound();
    let addr = format!("127.0.0.1:{}", link.port()).parse().unwrap();
    let console = Console::connect(addr, stations::lookup("3179", "2").unwrap(), None, Duration::from_secs(5)).unwrap();
    std::thread::sleep(Duration::from_millis(300));
    link.send_panel(&panel(), Some(1));
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(link.clients(), 0, "a refused client is never counted");
    assert!(!console.snapshot().text().contains("Sign On"));
    console.close();
    link.close();
}
