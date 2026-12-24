//! A family whose panel is the terminal's alone: no GTK window and no cairo picture.  Nothing
//! looks for a display, so none is asked for -- not an X server a forwarded DISPLAY names.

/// No variable names a display here.
pub(crate) const VARIABLES: &[&str] = &[];
/// A window's menus are in the window.
pub(crate) const DESKTOP_MENU_BAR: bool = false;

/// No icon is the application's to set here: the desktop takes a window's from its own records.
pub(crate) fn set_application_icon(_png: &[u8]) -> Result<(), String> {
    Ok(())
}


/// Why the host `host` has no window.
pub(crate) fn refusal(host: &str) -> String {
    format!("the panel is drawn in the terminal on {host}, which uses no window toolkit")
}

/// Moot, and answered so: the window is refused by `windowed` before a display is asked for,
/// and `hide` has nothing to take out of an environment that names none.
pub(crate) fn reachable_from(_get: &dyn Fn(&str) -> Option<String>) -> Result<(), String> {
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_terminal_only_host_names_itself_in_its_refusal() {
        for host in ["AIX", "IBM i"] {
            assert_eq!(super::refusal(host), format!("the panel is drawn in the terminal on {host}, which uses no window toolkit"));
        }
        assert_eq!(super::reachable_from(&|_| None), Ok(()));
    }
}
