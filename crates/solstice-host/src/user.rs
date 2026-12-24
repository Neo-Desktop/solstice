//! The user this process runs as.

use crate::os::imp;

/// The effective user ID.
pub fn euid() -> u32 {
    imp::user::euid()
}

/// The effective group ID.
pub fn egid() -> u32 {
    imp::user::egid()
}

/// The supplementary groups of this process.
pub fn groups() -> Vec<u32> {
    imp::user::groups()
}

/// The user name of `uid`, when the password database knows it.
pub fn user_name(uid: u32) -> Option<String> {
    imp::user::user_name(uid)
}

/// The group name of `gid`, when the group database knows it.
pub fn group_name(gid: u32) -> Option<String> {
    imp::user::group_name(gid)
}

/// The user's home directory.
pub fn home() -> Option<std::path::PathBuf> {
    imp::user::home()
}

/// The user's login name, as the session names it.
pub fn login() -> Option<String> {
    imp::user::login()
}

/// The host's name.
pub fn host_name() -> Option<String> {
    imp::user::host_name()
}

/// `~` and `~/...` as the home directory (`~` and a separator the host takes: `/`, and `\` on
/// a host that takes it); any other path, and any path when the home is not known, as it is.
pub fn expand_home(path: &str) -> String {
    match (path.strip_prefix('~'), home()) {
        (Some(rest), Some(home)) if rest.is_empty() || rest.starts_with(std::path::is_separator) => {
            format!("{}{rest}", home.display())
        }
        _ => path.to_string(),
    }
}
