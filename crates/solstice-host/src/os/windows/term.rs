//! The console, as a VT terminal: its input mode (raw: no line editing, no echo, Ctrl-C a key,
//! the keys as VT sequences), the keys read with a wait (the console input handle waited on,
//! then its key records read: the other records -- focus, mouse, the window's size -- are
//! left out), and its window's size.  The screen takes VT sequences while the keyboard is raw,
//! and its mode is restored with the keyboard's.  A console without VT input (before Windows 10
//! 1809) refuses the raw mode.

use super::abi::*;
use std::io;

/// A terminal is a handle; the standard ones are named by `GetStdHandle`'s numbers until
/// they are used.
pub(crate) type Raw = isize;
pub(crate) const STDIN: Raw = -10;
pub(crate) const STDOUT: Raw = -11;

pub(crate) fn raw_of(file: &std::fs::File) -> Raw {
    use std::os::windows::io::AsRawHandle;
    file.as_raw_handle() as Raw
}

fn handle(raw: Raw) -> Handle {
    // SAFETY: GetStdHandle reads no memory of ours.
    unsafe {
        match raw {
            STDIN => GetStdHandle(STD_INPUT_HANDLE),
            STDOUT => GetStdHandle(STD_OUTPUT_HANDLE),
            h => h as Handle,
        }
    }
}

/// The wait a read of the keys is given: the raw mode last set's.
static WAIT_TENTHS: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

impl Termios {
    pub(crate) fn raw_mode(&self, tenths: u8) -> Termios {
        Termios {
            input: (self.input & !(ENABLE_PROCESSED_INPUT | ENABLE_LINE_INPUT | ENABLE_ECHO_INPUT)) | ENABLE_VIRTUAL_TERMINAL_INPUT,
            // the panel draws with VT sequences: the screen is to take them
            output: self.output.map(|mode| mode | ENABLE_VIRTUAL_TERMINAL_PROCESSING),
            wait_tenths: tenths,
        }
    }

    pub(crate) fn raw_now(&self) -> bool {
        self.input & (ENABLE_LINE_INPUT | ENABLE_ECHO_INPUT) == 0
    }

    pub(crate) fn same(&self, other: &Termios) -> bool {
        self == other
    }
}

pub(crate) fn terminal_mode(tty: Raw) -> io::Result<Termios> {
    let (mut input, mut output) = (0, 0);
    // SAFETY: `input` and `output` are live u32s for the console to fill.
    unsafe {
        if GetConsoleMode(handle(tty), &mut input) == 0 {
            return Err(io::Error::last_os_error());
        }
        let output = (GetConsoleMode(handle(STDOUT), &mut output) != 0).then_some(output);
        Ok(Termios { input, output, wait_tenths: 0 })
    }
}

pub(crate) fn set_terminal_mode(tty: Raw, t: &Termios) -> io::Result<()> {
    // SAFETY: the console reads no memory of ours.
    unsafe {
        if SetConsoleMode(handle(tty), t.input) == 0 {
            let e = io::Error::last_os_error();
            if t.input & ENABLE_VIRTUAL_TERMINAL_INPUT != 0 {
                return Err(io::Error::new(
                    e.kind(),
                    format!("this console takes no VT input ({e}): Windows 10 1809 or later, or Windows Terminal, has it"),
                ));
            }
            return Err(e);
        }
        WAIT_TENTHS.store(t.wait_tenths, std::sync::atomic::Ordering::Relaxed);
        if let Some(mode) = t.output {
            SetConsoleMode(handle(STDOUT), mode);
        }
    }
    Ok(())
}

pub(crate) fn window_size(tty: Raw) -> Option<(usize, usize)> {
    let mut info = ConsoleScreenBufferInfo::default();
    // SAFETY: `info` is a live CONSOLE_SCREEN_BUFFER_INFO for the console to fill.
    if unsafe { GetConsoleScreenBufferInfo(handle(tty), &mut info) } == 0 {
        return None;
    }
    let w = &info.window;
    let (cols, rows) = ((w.right - w.left + 1) as usize, (w.bottom - w.top + 1) as usize);
    (cols > 0 && rows > 0).then_some((cols, rows))
}

/// What the keys read gave and a read had no room for: a high surrogate whose low one is in
/// the next batch of records, and bytes of the text decoded.
struct Pending {
    high: Option<u16>,
    bytes: std::collections::VecDeque<u8>,
}

static PENDING: std::sync::Mutex<Pending> = std::sync::Mutex::new(Pending { high: None, bytes: std::collections::VecDeque::new() });

/// As much of `bytes` as `buf` has room for, taken from it.
fn take(bytes: &mut std::collections::VecDeque<u8>, buf: &mut [u8]) -> usize {
    let n = bytes.len().min(buf.len());
    for (b, byte) in buf.iter_mut().zip(bytes.drain(..n)) {
        *b = byte;
    }
    n
}

pub(crate) fn read_keys(tty: Raw, buf: &mut [u8]) -> io::Result<usize> {
    let mut pending = PENDING.lock().unwrap_or_else(|p| p.into_inner());
    if !pending.bytes.is_empty() {
        return Ok(take(&mut pending.bytes, buf));
    }
    let h = handle(tty);
    let wait = std::time::Duration::from_millis(100 * u64::from(WAIT_TENTHS.load(std::sync::atomic::Ordering::Relaxed)));
    let deadline = std::time::Instant::now() + wait;
    let mut units: Vec<u16> = pending.high.take().into_iter().collect();
    loop {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        // SAFETY: a console input handle; no memory of ours.
        match unsafe { WaitForSingleObject(h, left.as_millis() as u32) } {
            WAIT_OBJECT_0 => {}
            WAIT_TIMEOUT => {
                pending.high = units.pop();
                return Ok(0); // the wait has passed with nothing typed
            }
            _ => return Err(io::Error::last_os_error()),
        }
        let mut waiting = 0;
        // SAFETY: `waiting` is a live u32.
        if unsafe { GetNumberOfConsoleInputEvents(h, &mut waiting) } == 0 {
            return Err(io::Error::last_os_error());
        }
        // about what fits: a key's character may be a surrogate pair, its UTF-8 up to four bytes
        let room = (buf.len() / 4).max(1) as u32;
        let mut records = vec![InputRecord::default(); waiting.clamp(1, room) as usize];
        let mut read = 0;
        // SAFETY: `records` is live and its length passed; the handle has input (waited on).
        if unsafe { ReadConsoleInputW(h, records.as_mut_ptr(), records.len() as u32, &mut read) } == 0 {
            return Err(io::Error::last_os_error());
        }
        for r in &records[..read as usize] {
            let (down, repeat, unit) = (r.event[0] != 0, r.event[1] & 0xffff, (r.event[2] >> 16) as u16);
            if r.event_type == KEY_EVENT && down && unit != 0 {
                units.extend(std::iter::repeat(unit).take(repeat.max(1) as usize));
            }
        }
        // a pair's high half last: its low one is in the next batch
        let high = if units.last().is_some_and(|u| (0xD800..0xDC00).contains(u)) { units.pop() } else { None };
        if !units.is_empty() {
            pending.high = high;
            let text: String = char::decode_utf16(units).map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER)).collect();
            pending.bytes.extend(text.as_bytes());
            return Ok(take(&mut pending.bytes, buf));
        }
        units.extend(high);
        if std::time::Instant::now() >= deadline {
            pending.high = units.pop();
            return Ok(0); // only other records came: focus, mouse, the window's size
        }
    }
}

/// A console that takes VT sequences shows 256 colours and, written to as the standard library
/// does (UTF-16), every character.  A terminal that names itself (`TERM`: mintty, ssh) has its
/// colours judged as a Unix host judges them; what it is written is the console's, so every
/// character shows there too.
pub(crate) fn abilities_from(get: &dyn Fn(&str) -> Option<String>) -> crate::term::Abilities {
    use crate::term::{Abilities, Colours};
    if get("NO_COLOR").is_some_and(|v| !v.is_empty()) {
        return Abilities { colours: Colours::None, unicode: true };
    }
    match get("TERM").filter(|t| !t.is_empty()) {
        Some(t) if t == "dumb" => Abilities { colours: Colours::None, unicode: true },
        Some(t) if t.contains("256") || get("COLORTERM").is_some_and(|v| !v.is_empty()) => Abilities { colours: Colours::Ansi256, unicode: true },
        Some(_) => Abilities { colours: Colours::Ansi16, unicode: true },
        None => Abilities { colours: Colours::Ansi256, unicode: true },
    }
}

/// Windows has no pseudo-terminal a test can open as files.
#[cfg(any(test, feature = "test-support"))]
pub(crate) fn open_pty() -> io::Result<(std::fs::File, std::fs::File)> {
    Err(io::Error::new(io::ErrorKind::Unsupported, "no pseudo-terminal on Windows"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A key going down (or up) with the character `unit`.
    fn key(unit: u16, down: bool) -> InputRecord {
        InputRecord { event_type: KEY_EVENT, event: [u32::from(down), 1, u32::from(unit) << 16, 0] }
    }

    /// The console's tests take it one at a time.
    static CONSOLE: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// A console buffer of this process's own console (none, or the one it has), opened by name.
    fn open(name: &str) -> Handle {
        let name: Vec<u16> = name.encode_utf16().chain([0]).collect();
        // SAFETY: a NUL-terminated wide name; the handle is the caller's.
        let h = unsafe {
            AllocConsole();
            CreateFileW(name.as_ptr(), GENERIC_READ | GENERIC_WRITE, FILE_SHARE_READ | FILE_SHARE_WRITE, std::ptr::null_mut(), OPEN_EXISTING, 0, std::ptr::null_mut())
        };
        assert_ne!(h as isize, INVALID_HANDLE_VALUE, "{}", io::Error::last_os_error());
        h
    }

    /// `units` typed, each a key going down.
    fn type_in(conin: Handle, units: impl Iterator<Item = u16>) {
        let typed: Vec<InputRecord> = units.map(|u| key(u, true)).collect();
        let mut written = 0;
        // SAFETY: the records are live and their count passed.
        assert_ne!(unsafe { WriteConsoleInputW(conin, typed.as_ptr(), typed.len() as u32, &mut written) }, 0);
    }

    /// What reads of at most `room` bytes give, until `want`'s length has come.
    fn read_all(tty: Raw, room: usize, want: usize) -> Vec<u8> {
        let mut buf = vec![0u8; room];
        let mut got = Vec::new();
        while got.len() < want {
            let n = read_keys(tty, &mut buf).unwrap();
            assert_ne!(n, 0, "the keys typed: {got:?}");
            got.extend_from_slice(&buf[..n]);
        }
        got
    }

    /// The keys typed into a console are read as a VT terminal sends them -- an arrow as its
    /// sequence, a character outside the BMP as UTF-8 -- the other records left out, and a
    /// read with nothing typed returns nothing once its wait has passed.
    #[test]
    fn the_keys_typed_are_read_as_vt_bytes_and_nothing_after_the_wait() {
        let _console = CONSOLE.lock().unwrap_or_else(|p| p.into_inner());
        let conin = open("CONIN$");
        let tty = conin as Raw;
        let raw = terminal_mode(tty).unwrap().raw_mode(1);
        set_terminal_mode(tty, &raw).unwrap();
        let focus = InputRecord { event_type: 0x0010, event: [1, 0, 0, 0] }; // FOCUS_EVENT
        let resize = InputRecord { event_type: 0x0004, event: [0x0019_0050, 0, 0, 0] }; // WINDOW_BUFFER_SIZE_EVENT
        let mut typed = vec![focus, key(0x1b, true), key(0x1b, false), key(u16::from(b'['), true), key(u16::from(b'A'), true), resize];
        typed.extend("q\u{1F600}".encode_utf16().map(|u| key(u, true)));
        let mut written = 0;
        // SAFETY: the records are live and their count passed.
        assert_ne!(unsafe { WriteConsoleInputW(conin, typed.as_ptr(), typed.len() as u32, &mut written) }, 0);
        let mut buf = [0u8; 64];
        let want = "\x1b[Aq\u{1F600}".as_bytes();
        let mut got = Vec::new();
        while got.len() < want.len() {
            let n = read_keys(tty, &mut buf).unwrap();
            assert_ne!(n, 0, "the keys typed: {got:?}");
            got.extend_from_slice(&buf[..n]);
        }
        assert_eq!(got, want);
        let t0 = std::time::Instant::now();
        assert_eq!(read_keys(tty, &mut buf).unwrap(), 0, "nothing typed");
        assert!(t0.elapsed() >= std::time::Duration::from_millis(90), "after its wait: {:?}", t0.elapsed());
        // SAFETY: the handle is ours.
        unsafe { CloseHandle(conin) };
    }

    /// A read with room for less than what was typed gives the rest to the next: a surrogate
    /// pair split between two batches of records is one character, a character a key repeats
    /// is cut nowhere.
    #[test]
    fn keys_beyond_a_read_come_whole_with_the_next() {
        let _console = CONSOLE.lock().unwrap_or_else(|p| p.into_inner());
        let conin = open("CONIN$");
        let tty = conin as Raw;
        let saved = terminal_mode(tty).unwrap();
        set_terminal_mode(tty, &saved.raw_mode(1)).unwrap();
        // room for one record a read: the pair's halves come in two batches
        type_in(conin, "\u{1F600}a".encode_utf16());
        assert_eq!(read_all(tty, 4, 5), "\u{1F600}a".as_bytes());
        // one record, its key repeated three times: six bytes for a read of four
        let repeated = InputRecord { event_type: KEY_EVENT, event: [1, 3, 0xE9 << 16, 0] };
        let mut written = 0;
        // SAFETY: the record is live and its count passed.
        assert_ne!(unsafe { WriteConsoleInputW(conin, &repeated, 1, &mut written) }, 0);
        assert_eq!(read_all(tty, 4, 6), "\u{E9}\u{E9}\u{E9}".as_bytes());
        set_terminal_mode(tty, &saved).unwrap();
        // SAFETY: the handle is ours.
        unsafe { CloseHandle(conin) };
    }

    /// The raw mode has the screen take VT sequences, and the mode saved before it gives the
    /// screen its own mode back.
    #[test]
    fn the_screen_is_given_its_mode_back() {
        let _console = CONSOLE.lock().unwrap_or_else(|p| p.into_inner());
        let (conin, conout) = (open("CONIN$"), open("CONOUT$"));
        let tty = conin as Raw;
        let mode = |h| {
            let mut m = 0;
            // SAFETY: `m` is a live u32 for the console to fill.
            assert_ne!(unsafe { GetConsoleMode(h, &mut m) }, 0);
            m
        };
        // SAFETY: the process's standard output, made the console's screen; no memory of ours.
        let stdout = unsafe {
            let stdout = GetStdHandle(STD_OUTPUT_HANDLE);
            SetStdHandle(STD_OUTPUT_HANDLE, conout);
            SetConsoleMode(conout, mode(conout) & !ENABLE_VIRTUAL_TERMINAL_PROCESSING);
            stdout
        };
        let before = mode(conout);
        let saved = terminal_mode(tty).unwrap();
        set_terminal_mode(tty, &saved.raw_mode(1)).unwrap();
        assert_ne!(mode(conout) & ENABLE_VIRTUAL_TERMINAL_PROCESSING, 0, "raw: VT sequences");
        set_terminal_mode(tty, &saved).unwrap();
        assert_eq!(mode(conout), before, "restored");
        // SAFETY: the standard output as it was; the handles are ours.
        unsafe {
            SetStdHandle(STD_OUTPUT_HANDLE, stdout);
            CloseHandle(conout);
            CloseHandle(conin);
        }
    }
}
