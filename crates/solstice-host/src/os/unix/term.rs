//! A terminal's mode (termios) and size (TIOCGWINSZ), and a pseudo-terminal.

use super::{ffi, os_error};
use std::io;
use crate::os::abi::*;

/// A terminal is a descriptor.
pub(crate) type Raw = i32;
pub(crate) const STDIN: Raw = 0;
pub(crate) const STDOUT: Raw = 1;

pub(crate) fn raw_of(file: &std::fs::File) -> Raw {
    use std::os::unix::io::AsRawFd;
    file.as_raw_fd()
}

impl Termios {
    pub(crate) fn raw_mode(&self, tenths: u8) -> Termios {
        let mut t = *self;
        t.c_iflag &= !(BRKINT | INPCK | ISTRIP | ICRNL | IXON);
        t.c_lflag &= !(ISIG | ICANON | ECHO | IEXTEN);
        t.c_cc[VMIN] = 0;
        t.c_cc[VTIME] = tenths;
        t
    }

    pub(crate) fn raw_now(&self) -> bool {
        self.c_lflag & (ICANON | ECHO) == 0
    }

    pub(crate) fn same(&self, other: &Termios) -> bool {
        let (mut a, mut b) = (*self, *other);
        a.c_lflag &= !LFLAG_NOISE;
        b.c_lflag &= !LFLAG_NOISE;
        a == b
    }
}

pub(crate) fn terminal_mode(fd: i32) -> std::io::Result<Termios> {
    // SAFETY: `struct termios` is plain integers, for which all zeroes is a value.
    let mut t: Termios = unsafe { std::mem::zeroed() };
    // SAFETY: `t` is a live `struct termios` for tcgetattr to fill.
    if unsafe { ffi::tcgetattr(fd, &mut t) } != 0 {
        return Err(os_error());
    }
    Ok(t)
}

pub(crate) fn set_terminal_mode(fd: i32, t: &Termios) -> std::io::Result<()> {
    // SAFETY: `t` is a live `struct termios`, which tcsetattr only reads.
    if unsafe { ffi::tcsetattr(fd, TCSANOW, t) } != 0 {
        return Err(os_error());
    }
    Ok(())
}

pub(crate) fn window_size(fd: i32) -> Option<(usize, usize)> {
    let mut ws = [0u16; 4]; // struct winsize: rows, columns, and the pixels
    // SAFETY: `ws` is a live `struct winsize` for the request to fill.
    if unsafe { ffi::ioctl(fd, TIOCGWINSZ as std::os::raw::c_ulong, ws.as_mut_ptr() as *mut std::os::raw::c_void) } != 0 {
        return None;
    }
    (ws[0] != 0 && ws[1] != 0).then_some((ws[1] as usize, ws[0] as usize))
}

#[cfg(any(test, feature = "test-support"))]
pub(crate) fn open_pty() -> std::io::Result<(std::fs::File, std::fs::File)> {
    use std::os::raw::c_char;
    use std::os::unix::fs::OpenOptionsExt;
    use std::os::unix::io::FromRawFd;
    // SAFETY: the descriptor is ours, and the name buffer is live and its length passed.
    unsafe {
        let fd = ffi::posix_openpt(O_RDWR | O_NOCTTY);
        if fd < 0 {
            return Err(os_error());
        }
        let master = std::fs::File::from_raw_fd(fd);
        if ffi::grantpt(fd) != 0 || ffi::unlockpt(fd) != 0 {
            return Err(os_error());
        }
        // ptsname's buffer is the C library's, shared: one caller at a time (AIX has no
        // ptsname_r)
        static NAMING: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let path = {
            let _one = NAMING.lock().unwrap_or_else(|e| e.into_inner());
            let name: *const c_char = ffi::ptsname(fd);
            if name.is_null() {
                return Err(os_error());
            }
            std::ffi::CStr::from_ptr(name).to_string_lossy().to_string()
        };
        let slave = std::fs::OpenOptions::new().read(true).write(true).custom_flags(O_NOCTTY).open(path)?;
        Ok((master, slave))
    }
}

pub(crate) fn read_keys(tty: Raw, buf: &mut [u8]) -> io::Result<usize> {
    // the raw mode's VMIN 0 and VTIME make the read return after its wait
    // SAFETY: `buf` is live and its length passed.
    let n = unsafe { ffi::read(tty, buf.as_mut_ptr() as *mut std::os::raw::c_void, buf.len()) };
    if n < 0 {
        let e = os_error();
        return if e.kind() == io::ErrorKind::Interrupted { Ok(0) } else { Err(e) };
    }
    Ok(n as usize)
}

/// The terminal's by its name and the locale: `NO_COLOR` or `TERM=dumb` no colours, a
/// 256-colour TERM or a COLORTERM 256, else 16; Unicode when the locale is UTF-8.
pub(crate) fn abilities_from(get: &dyn Fn(&str) -> Option<String>) -> crate::term::Abilities {
    use crate::term::{Abilities, Colours};
    let term = get("TERM").unwrap_or_default();
    let colours = if get("NO_COLOR").is_some_and(|v| !v.is_empty()) || term == "dumb" {
        Colours::None
    } else if term.contains("256") || get("COLORTERM").is_some_and(|v| !v.is_empty()) {
        Colours::Ansi256
    } else {
        Colours::Ansi16
    };
    let locale = ["LC_ALL", "LC_CTYPE", "LANG"].iter().filter_map(|k| get(k)).find(|v| !v.is_empty()).unwrap_or_default();
    let l = locale.to_ascii_lowercase();
    Abilities { colours, unicode: l.contains("utf-8") || l.contains("utf8") }
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_locale_says_whether_the_characters_are_unicode() {
        let ascii = |k: &str| (k == "TERM").then(|| "xterm".to_string());
        assert!(!super::abilities_from(&ascii).unicode, "no locale: ASCII");
        let utf8 = |k: &str| match k {
            "TERM" => Some("xterm".to_string()),
            "LANG" => Some("en_US.UTF-8".to_string()),
            _ => None,
        };
        assert!(super::abilities_from(&utf8).unicode);
    }
}
