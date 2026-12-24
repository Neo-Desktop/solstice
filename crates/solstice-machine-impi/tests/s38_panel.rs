//! A small System/38 program for the `s38-toy` image kind: its task writes one panel of text to
//! the console (OU 02) through the console's OU task and then ends with a Terminate Immediately
//! carrying its code, which the operator/service panel's numbered lights show.  The
//! image is built here from the byte table below, so the test needs no assembler; it runs on the
//! S/38 machine with the console device the system shows to a TN5250 client.
//!
//! The image is flat, placed at real 0 and run V=R (S/38 SIDs 0000 0100..: V=R `0000 0100
//! xxxx` is real `xxxx`, SC21-9037-03 p.2-13).  Object formats are SC21-9037-03's (TDQ p.5-4,
//! TDE p.5-5..5-9, SRQ p.5-11, SRM p.5-12, ORE and FOB p.7-12..7-19, QCT p.7-29..7-31, the OU
//! task's base registers p.7-8); the console's FOB, the key the OREs travel with and the write
//! stream's layout are the ones SM1's console IOM uses.
//!
//! ```text
//! real    what
//! 000000  CAT: +52 the prime TDQ, V=R 0000 0100 0100 (the rest zero: no SVL table, ACQ,
//!         timers or machine check handler)
//! 000100  prime TDQ: TDEs enqueued, the first the program's task (0200)
//! 000110  the console's OUQ: an SRQ with its OU task (0300) waiting, key length 4
//! 000130  the program's IOMQ: an SRQ, key length 4, empty
//! 000170  the console's QCT: type D8, event limit 000A; +10 the SRC its OU task waits on while
//!         the device works (limit 1); +1C the key the OU task receives its OUQ with, 28000000
//! 000200  the program's TDE: priority X'10', on the prime TDQ, status ILC 0 CC 0, IAR 2000;
//!         B0 = the code (2000), B1 = the CAT and the queues (0), B2 = the data (0800),
//!         B3 = the write stream (1000)
//! 000300  the console's OU task's TDE: priority X'08', waiting on its OUQ, status bit 1 (an
//!         HMC procedure); B9 = D0B8 (search: key equal), BA = the IOMQ it answers to, BD =
//!         the QCT, BE = its OUQ, BF = the key's address
//! 000400  the write ORE: an SRM (type 011) keyed 28000000, BSTAT at +E; its one FOB at +10:
//!         C6 88 (end of program, set data address), data address the stream, OU 02, command
//!         01 (write), command/response 00 00 00 00 04 07 (the stream's length in E-F)
//! 000800  data: +0 the key 28000000, +4 the write ORE's address
//! 001000  the write stream: SBA row 0 col 0, the 16 rows of 64 characters, the last position
//!         the protected attribute X'24', SBA row 15 col 0, IC
//! 002000  the code
//! ```
//!
//! The code, each instruction's bytes (in this crate's disassembler's notation) and what it does:
//!
//! ```text
//! 2000  94402004      L      B4,004(B2)            B4 <- the write ORE's address (data +4)
//! 2004  AB00400E0000  MVHI   00E(B4),0000          its BSTAT cleared
//! 200A  68481110      SENDM  B4,8,110(B1)          the ORE to the console's OUQ: the OU task
//!                                                  runs its FOB and returns it
//! 200E  D96811302000  RECM   B6,8,130(B1),000(B2)  wait for it on the IOMQ, key 28000000
//! 2014  D101600E0020  CBIBN  00E(B6),01,@0020      BSTAT byte E not X'01' (complete): to FAIL
//! 201A  54105338      LHRI   R1,0,5338             R1 = the program's code (chosen here)
//! 201E  0D14          TI     R1                    the end: no machine check handler, the check
//!                                                  stop, 5338 on the numbered lights
//! 2020  54100832      LHRI   R1,0,0832             FAIL: R1 = 0832, the code SC21-9037-03 p.7-78
//!                                                  gives a channel command that failed
//! 2024  0D14          TI     R1
//! ```
//!
//! (`@` offsets are from B0, the code's base.)

use solstice_cpu_impi::address::RealAddress;
use solstice_cpu_impi::system::Halt;
use solstice_machine_impi::s38::{Console, Lights, S38Channel};
use solstice_machine_impi::s38_console::{ConsoleDevice, DisplayScreen, COLS, ROWS};

/// The panel's text, rows 0-15 (EBCDIC in the stream; rows not listed are blank).
const PANEL: [(usize, &str); 4] = [
    (1, "SOLSTICE SYSTEM/38"),
    (3, "ONE PANEL WRITTEN BY AN IMP PROGRAM THROUGH THE CONSOLE OU"),
    (5, "THE PROGRAM NOW ENDS: ITS CODE IS ON THE PANEL'S LIGHTS"),
    (14, "END OF PANEL"),
];

/// The program's code, and the failure's.
const CODE: u16 = 0x5338;
const FAILED: u16 = 0x0832;

/// The image: the byte table of the module docs, then the stream from [`PANEL`].
fn panel_image() -> Vec<u8> {
    let mut m = vec![0u8; 0x2030];
    let mut put = |at: usize, h: &str| {
        let s: String = h.chars().filter(|c| !c.is_whitespace()).collect();
        for (k, i) in (0..s.len()).step_by(2).enumerate() {
            m[at + k] = u8::from_str_radix(&s[i..i + 2], 16).expect("hex");
        }
    };
    // the CAT's prime TDQ, and the TDQ: TDEs enqueued (X'10'), the first at 0200
    put(0x52, "0000 0100 0100");
    put(0x100, "1000 0000 0100 0200");
    // the console's OUQ (an SRQ, X'40', its OU task waiting: X'10'; key length 4 as 0003) and
    // the IOMQ (an SRQ, empty)
    put(0x110, "5000 0000 0100 0300  0003 0000 0000 0000");
    put(0x130, "4000 0000 0000 0000  0003 0000 0000 0000");
    // the QCT: type D8, event limit 000A; its SRC (count 0, limit 1); the OU task's key
    put(0x170, "D800 0000 0000 0000  000A 0000 0000 0000");
    put(0x180, "8000 0000 0000 0000  0000 0001  2800 0000");
    // the program's TDE: TDE (X'20') enqueued (X'04'), prime (X'01'); +08 priority 10; +14 the
    // exception mask; +16 the TDQ it is on (and +1E); +2C status; +30 the IAR; +32.. B0-B3
    put(0x200, "2500 0000 0000 0000  0000 0010 0000 0000");
    put(0x214, "F780  0000 0100 0100  0000  0000 0100 0100");
    put(0x22C, "0000 0008  2000");
    put(0x232, "0000 0100 2000  0000 0100 0000  0000 0100 0800  0000 0100 1000");
    // the console's OU task: priority 08, waiting on its OUQ (+16), status bit 1 (+2C); its
    // base registers B9, BA, BD, BE, BF (+32 + 6n)
    put(0x300, "2500 0000 0000 0000  0000 0008 0000 0000");
    put(0x314, "F780  0000 0100 0110  0000  0000 0100 0100");
    put(0x32C, "4000 0000");
    put(0x332 + 6 * 9, "0000 0000 D0B8  0000 0100 0130");
    put(0x332 + 6 * 0xD, "0000 0100 0170  0000 0100 0110  0000 0100 018C");
    // the write ORE and its FOB
    put(0x400, "6000 0000 0000 0000  2800 0000 0000 0000");
    put(0x410, "C688 0000 0100 1000  0201 0000 0000 0407");
    // the data: the key, the ORE's address
    put(0x800, "2800 0000  0000 0100 0400");
    // the code
    put(0x2000, "9440 2004  AB00 400E 0000  6848 1110  D968 1130 2000  D101 600E 0020");
    put(0x201A, "5410 5338  0D14  5410 0832  0D14");
    // the stream: SBA 0,0, the rows, attribute X'24' last, SBA 15,0, IC: X'407' bytes
    let mut rows = vec![0x40u8; ROWS * COLS];
    for (r, text) in PANEL {
        let e = solstice_formats::ebcdic::cp037_encode(text).expect("EBCDIC");
        rows[r * COLS..r * COLS + e.len()].copy_from_slice(&e);
    }
    rows[ROWS * COLS - 1] = 0x24;
    let stream = [&[0x11, 0x00, 0x00][..], &rows, &[0x11, 0x0F, 0x00, 0x13]].concat();
    assert_eq!(stream.len(), 0x407, "the FOB's length");
    m[0x1000..0x1000 + stream.len()].copy_from_slice(&stream);
    m
}

#[test]
fn the_program_writes_its_panel_to_the_console_and_ends_with_its_code_on_the_lights() {
    let image = panel_image();
    let device = ConsoleDevice::shared();
    let channel = S38Channel { console: Console { screen: Box::new(DisplayScreen { device: device.clone() }) }, ..Default::default() };
    let mut cpu = solstice_machine_impi::s38::processor(&image, 2 << 20, channel, solstice_machine_impi::observers(())).unwrap();
    let running = Lights::of(&mut cpu, None, false);
    assert!(running.control_supply && running.run && !running.machine_check && running.indicator == 0, "before the end: {running:?}");
    let end = cpu.run_to(2_000).expect_err("the program ends");
    assert_eq!(end, Halt::Terminate { reg: 1, code: CODE }, "the program's Terminate Immediately, not the failure's {FAILED:04X}");
    {
        let d = device.lock().unwrap();
        let text = d.text();
        for (r, line) in text.iter().enumerate() {
            let want = PANEL.iter().find(|p| p.0 == r).map_or("", |p| p.1);
            assert_eq!(line.trim_end(), want, "row {r}: {text:#?}");
        }
        assert_eq!(d.writes, 1, "one write");
        assert_eq!(d.buffer[ROWS * COLS - 1], 0x24, "the attribute in the last position");
        assert_eq!((d.cursor / COLS, d.cursor % COLS), (15, 0), "IC at SBA row 15 col 0");
        assert!(!d.read_pending, "the program reads nothing");
    }
    let at = RealAddress::new;
    assert_eq!(cpu.cpu.mem.u16(at(0x400 + 0xE)), 0x0100, "the write ORE came back command complete");
    assert_eq!(cpu.cpu.b[6], 0x0000_0100_0400, "the program received its ORE");
    // the panel at the check stop: Machine Check and Manual, Run dark, the code on lights 0-15
    let lights = Lights::of(&mut cpu, Some(&end), false);
    assert_eq!((lights.control_supply, lights.machine_check, lights.manual, lights.run, lights.io), (true, true, true, false, true), "{lights:?}");
    assert_eq!(lights.indicator, CODE);
    let lit: Vec<usize> = (0..16).filter(|n| lights.numbered(*n)).collect();
    assert_eq!(lit, [1, 3, 6, 7, 10, 11, 12], "5338 = 0101 0011 0011 1000");
}
