//! The terminal: its mode and its size.

use crate::os::imp;

/// A terminal's mode, as the host keeps it.
pub use crate::os::abi::Termios;

/// A terminal, or what may be one: the process's keyboard, its screen, or an open file.  It
/// borrows nothing: the file it was taken of must stay open while it is used.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Tty(pub(crate) imp::term::Raw);

impl Tty {
    /// The process's standard input: its keyboard, when it has one.
    pub fn stdin() -> Tty {
        Tty(imp::term::STDIN)
    }

    /// The process's standard output: its screen, when it has one.
    pub fn stdout() -> Tty {
        Tty(imp::term::STDOUT)
    }

    /// The open file `file` (a pseudo-terminal, say).
    pub fn of(file: &std::fs::File) -> Tty {
        Tty(imp::term::raw_of(file))
    }
}

impl Termios {
    /// This mode with the keyboard raw: no line editing, no echo, no signal keys (Ctrl-C is a
    /// byte), no flow control; a read returns what has been typed, or nothing after `tenths`
    /// tenths of a second.  Output is processed as before.
    pub fn raw(&self, tenths: u8) -> Termios {
        self.raw_mode(tenths)
    }

    /// Whether the keyboard is raw (no line editing, no echo).
    pub fn is_raw(&self) -> bool {
        self.raw_now()
    }

    /// Whether this is the mode `other` is, but for what the host changes by itself.
    pub fn same_mode(&self, other: &Termios) -> bool {
        self.same(other)
    }
}

/// The terminal mode of `tty`.
pub fn terminal_mode(tty: Tty) -> std::io::Result<Termios> {
    imp::term::terminal_mode(tty.0)
}

/// Set the terminal mode of `tty`, now.
pub fn set_terminal_mode(tty: Tty, t: &Termios) -> std::io::Result<()> {
    imp::term::set_terminal_mode(tty.0, t)
}

/// The size of the terminal `tty` is, in (columns, rows); `None` when it is not a terminal or
/// does not say.
pub fn window_size(tty: Tty) -> Option<(usize, usize)> {
    imp::term::window_size(tty.0)
}

/// A pseudo-terminal: the controlling side and the terminal it drives.
#[cfg(any(test, feature = "test-support"))]
pub fn open_pty() -> std::io::Result<(std::fs::File, std::fs::File)> {
    imp::term::open_pty()
}

/// What has been typed at `tty` since the last read, as a VT terminal sends it (a key's
/// character, `ESC [ A` for the up arrow ...), or nothing once the wait its raw mode was given
/// ([`Termios::raw`]) has passed with nothing typed.
pub fn read_keys(tty: Tty, buf: &mut [u8]) -> std::io::Result<usize> {
    imp::term::read_keys(tty.0, buf)
}

/// The colours a terminal shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Colours {
    None,
    Ansi16,
    Ansi256,
}

/// What the terminal can show: its colours, and whether it shows Unicode (else ASCII only).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Abilities {
    pub colours: Colours,
    pub unicode: bool,
}

/// What the process's terminal can show, by the environment `get` reads (`NO_COLOR` none,
/// always) and what the host knows of its terminals.
pub fn abilities_from(get: &dyn Fn(&str) -> Option<String>) -> Abilities {
    imp::term::abilities_from(get)
}

/// [`abilities_from`] the process's environment.
pub fn abilities() -> Abilities {
    abilities_from(&|k| std::env::var(k).ok())
}
