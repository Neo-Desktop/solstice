//! A console driven by the connection: the host's records applied to the core, the operator's keys turned into
//! replies and sent back.  It knows nothing of how the console is drawn or how a key arrives, so a terminal and a
//! window share it.  The log, when one is open, keeps every record both ways in hex, a non-display field's data
//! masked (a password among a reply or the host's resync after a key).

use std::io::Write;
use std::time::Instant;

use crate::core::{is_attribute, Console, Key, COLS, ROWS, SIZE};
use crate::native;
use crate::net;

/// The console and its connection.
pub struct Session {
    pub con: Console,
    /// A read is out: the keyboard may send.
    pub read_out: bool,
    send: net::Sender,
    log: Option<std::fs::File>,
    t0: Instant,
}

impl Session {
    /// A session over `send`, logging to `log` when one is open.
    pub fn new(send: net::Sender, log: Option<std::fs::File>) -> Session {
        Session { con: Console::new(), read_out: false, send, log, t0: Instant::now() }
    }

    fn log(&mut self, dir: &str, what: &str) {
        if let Some(f) = &mut self.log {
            let _ = writeln!(f, "{:10.3} {dir} {what}", self.t0.elapsed().as_secs_f64());
        }
    }

    /// A record from the host, applied to the console.
    pub fn apply(&mut self, rec: &[u8]) -> Result<(), String> {
        self.log("<", &masked_screen(rec));
        match rec {
            [native::SCREEN, ver, rows, cols, cr, cc, flags, buf @ ..] => {
                if *ver != native::VERSION || (*rows as usize, *cols as usize) != (ROWS, COLS) || buf.len() < SIZE {
                    return Err(format!("the host's console protocol is version {ver}, {rows} x {cols}: this client knows version {}, 16 x 64", native::VERSION));
                }
                self.con.load(&buf[..SIZE], (*cr as usize, *cc as usize), flags & native::FLAG_LOCKED != 0);
                self.con.load_indicators(flags & native::FLAG_ALARM != 0, flags & native::FLAG_ATTENTION != 0);
                self.read_out = flags & native::FLAG_READ != 0;
            }
            // the write and the read go through the device's own functions (core::Console): the client holds the
            // buffer and the keyboard as the device does
            [native::WRITE, cr @ ..] if cr.len() >= 6 => self.con.write(&cr[..6], &cr[6..]),
            [native::READ, cr @ ..] => {
                self.read_out = true;
                self.con.read(cr);
            }
            [native::READ_END, how @ ..] => {
                self.read_out = false;
                // a cancelled read leaves the keyboard locked, as the Cancel leaves the console's
                if how.first() == Some(&native::BY_CANCEL) {
                    self.con.read(&[0x00, 0x20]);
                }
            }
            _ => {} // receivers ignore what they do not know
        }
        Ok(())
    }

    /// Press one key.  An attention key's reply is sent back.
    pub fn press(&mut self, key: &Key) -> Result<(), String> {
        if let Some(reply) = self.con.press(key) {
            let mut rec = vec![native::REPLY];
            rec.extend_from_slice(&reply);
            let shown = masked(&self.con, &rec);
            self.log(">", &shown);
            self.send.send(&rec).map_err(|e| format!("send failed: {e}"))?;
        }
        Ok(())
    }

    /// Send System Request.
    pub fn sys_req(&mut self) -> Result<(), String> {
        self.log(">", "FC");
        self.send.send(&[native::SYS_REQ]).map_err(|e| format!("send failed: {e}"))
    }

    /// A keying error the frontend found itself (Hex's first digit below 4): Reset Required.
    pub fn keyboard_error(&mut self) {
        self.con.keyboard_error();
    }
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02X}")).collect()
}

/// A reply as the log shows it: the data of a field whose attribute is non-display (X'02') masked.
fn masked(con: &Console, rec: &[u8]) -> String {
    let mut out = rec.to_vec();
    let mut i = 4;
    while i + 2 < out.len() && out[i] == 0x11 {
        let start = (out[i + 1] as usize * COLS + out[i + 2] as usize) % SIZE;
        let end = out[i + 3..].iter().position(|&b| b == 0x11).map_or(out.len(), |p| i + 3 + p);
        // the field's attribute is the cell before it, wrapping as the buffer's addresses do
        let hidden = con.buffer()[(start + SIZE - 1) % SIZE] & 0x02 != 0;
        if hidden {
            out[i + 3..end].fill(0x5C); // '*'
        }
        i = end;
    }
    hex(&out)
}

/// A record from the host as the log shows it: in a screen record, the cells of non-display fields masked (the
/// host's resync after a key carries what was typed, a password among it).
fn masked_screen(rec: &[u8]) -> String {
    let mut out = rec.to_vec();
    if out.first() == Some(&native::SCREEN) && out.len() >= 7 + SIZE {
        let mut hidden = false;
        for b in &mut out[7..7 + SIZE] {
            if is_attribute(*b) {
                hidden = *b & 0x02 != 0;
            } else if hidden && *b > 0x40 {
                *b = 0x5C;
            }
        }
    }
    hex(&out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_screen_of_another_version_or_shape_is_refused() {
        let (listener, mut s) = session();
        let screen = |ver: u8, rows: u8, cols: u8| {
            let mut rec = vec![native::SCREEN, ver, rows, cols, 1, 2, native::FLAG_READ];
            rec.extend_from_slice(&[0x40; SIZE]);
            rec
        };
        assert_eq!(s.apply(&screen(1, 16, 64)), Ok(()));
        assert!(s.read_out && s.con.cursor_rc() == (1, 2));
        // the record's flags carry the alarm and the Attention indicator; a relayed write moves them after
        assert!(!s.con.attention() && !s.con.alarm());
        let mut lit = screen(1, 16, 64);
        lit[6] |= native::FLAG_ATTENTION | native::FLAG_ALARM;
        assert_eq!(s.apply(&lit), Ok(()));
        assert!(s.con.attention() && s.con.alarm() && s.con.take_sound());
        assert_eq!(s.apply(&[native::WRITE, 0x00, 0x15, 0, 0, 0, 0]), Ok(()));
        assert!(!s.con.attention() && !s.con.alarm(), "unlock, alarm off, Attention off");
        assert!(s.apply(&screen(2, 16, 64)).unwrap_err().contains("version 2"));
        assert!(s.apply(&screen(1, 32, 32)).is_err(), "1024 cells, but not 16 x 64");
        assert!(s.apply(&screen(1, 16, 64)[..100]).is_err(), "a short buffer");
        drop(listener);
    }

    /// A session on a connection to a listener of the test's own.
    fn session() -> (std::net::TcpListener, Session) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let send = net::connect(&listener.local_addr().unwrap().to_string(), |_| true).unwrap();
        (listener, Session::new(send, None))
    }

    #[test]
    fn a_reply_logs_a_non_display_fields_data_masked() {
        let mut c = Console::new();
        c.write(&[0, 0], &[0x11, 0, 0, 0x22, 0x40, 0x40, 0x24, 0x11, 1, 0, 0x30, 0x40, 0x24]);
        let rec = [0x12, 0xF1, 0, 3, 0x11, 0, 1, 0xE2, 0xC5, 0x11, 1, 1, 0xC1, 0x40];
        assert_eq!(masked(&c, &rec), "12F100031100015C5C110101C140");
        let mut screen = vec![native::SCREEN, 1, 16, 64, 0, 0, 0x80];
        screen.extend_from_slice(c.buffer());
        screen[7 + 1] = 0xE2;
        screen[7 + 65] = 0xC1;
        let shown = masked_screen(&screen);
        assert_eq!(&shown[14..22], "225C4024", "the non-display field's typed cell masked");
        assert_eq!(&shown[(7 + 64) * 2..(7 + 66) * 2], "30C1", "a displayed field's kept");
    }
}
