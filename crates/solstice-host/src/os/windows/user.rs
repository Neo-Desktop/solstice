//! The user: Windows names it and its home in the environment; it has no Unix user or group
//! numbers.

pub(crate) fn euid() -> u32 {
    0
}

pub(crate) fn egid() -> u32 {
    0
}

pub(crate) fn groups() -> Vec<u32> {
    Vec::new()
}

pub(crate) fn user_name(_uid: u32) -> Option<String> {
    None
}

pub(crate) fn group_name(_gid: u32) -> Option<String> {
    None
}

fn var(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.is_empty())
}

pub(crate) fn home() -> Option<std::path::PathBuf> {
    var("USERPROFILE").map(std::path::PathBuf::from)
}

pub(crate) fn login() -> Option<String> {
    var("USERNAME")
}

pub(crate) fn host_name() -> Option<String> {
    var("COMPUTERNAME")
}
