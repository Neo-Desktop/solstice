//! X11 and Wayland: the display the environment names.

/// The window is X11's or Wayland's, where one is reached.
pub(crate) fn windowed() -> Result<(), String> {
    Ok(())
}

/// The variables that name a display: X11's and Wayland's.
pub(crate) const VARIABLES: &[&str] = &["DISPLAY", "WAYLAND_DISPLAY"];
/// A window's menus are in the window.
pub(crate) const DESKTOP_MENU_BAR: bool = false;

/// No icon is the application's to set here: the desktop takes a window's from its own records.
pub(crate) fn set_application_icon(_png: &[u8]) -> Result<(), String> {
    Ok(())
}


/// A display is one DISPLAY or WAYLAND_DISPLAY names, not empty.  GTK would go further -- with
/// GDK_BACKEND=wayland and WAYLAND_DISPLAY unset, libwayland connects to the session's default
/// socket -- so a command run with both unset, as a test is, would still put a window on the
/// desktop.
pub(crate) fn reachable_from(get: &dyn Fn(&str) -> Option<String>) -> Result<(), String> {
    if VARIABLES.iter().any(|k| get(k).is_some_and(|v| !v.is_empty())) {
        Ok(())
    } else {
        Err("no display reachable (DISPLAY / WAYLAND_DISPLAY unset)".to_string())
    }
}
