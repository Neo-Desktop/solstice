//! The display a window is put on: whether this process reaches one, and the environment that
//! tells a process of it.  X11 and Wayland are reached through the display the environment
//! names; Windows' desktop and macOS's window server are the login session's own.  On AIX and
//! IBM i the panel is the terminal's, and no display is looked for.

use crate::os::imp;
use std::process::Command;

/// Whether a window this process opens has a display to go to, by the environment `get` reads:
/// `Ok`, or why not, in words.
pub fn reachable_from(get: &dyn Fn(&str) -> Option<String>) -> Result<(), String> {
    imp::display::reachable_from(get)
}

/// [`reachable_from`] the process's environment.
pub fn reachable() -> Result<(), String> {
    reachable_from(&|k| std::env::var_os(k).map(|v| v.to_string_lossy().into_owned()))
}

/// Whether a window is this host's at all: `Ok`, or why it has none, in words.  A family whose
/// panel is the terminal's alone answers why, and no toolkit is looked for there -- the
/// question of a display ([`reachable`]) does not arise.
pub fn windowed() -> Result<(), String> {
    imp::display::windowed()
}

/// Whether a window's menus belong in the desktop's own menu bar (a Mac's, at the top of the
/// screen) instead of in the window.
pub fn desktop_menu_bar() -> bool {
    imp::display::DESKTOP_MENU_BAR
}

/// Give the running application the icon in `png` (a PNG file's bytes), where an application's
/// icon is its own to set: a Mac's Dock shows it.  Elsewhere the desktop takes a window's icon
/// from its own records, and this does nothing.  Called on the thread the window runs on, once
/// the window's toolkit has started.
pub fn set_application_icon(png: &[u8]) -> Result<(), String> {
    imp::display::set_application_icon(png)
}

/// The environment variables that name a display: none where the display is the session's own.
pub fn variables() -> &'static [&'static str] {
    imp::display::VARIABLES
}

/// `command` with the display its environment would name taken out, so the program it runs
/// reaches none that way.  Where the display is the session's own (Windows, macOS), or none is
/// looked for (AIX), there is nothing to take out: the program's own switch keeps its window
/// shut there.
pub fn hide(command: &mut Command) -> &mut Command {
    for name in variables() {
        command.env_remove(name);
    }
    command
}
