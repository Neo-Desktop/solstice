//! What the host says of itself: for a manifest, a heartbeat.

use crate::os::imp;

/// The host's kernel, load, memory and processor, as it words them; empty where it does not
/// say.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HostFacts {
    pub kernel: String,
    pub loadavg: String,
    pub mem_total: String,
    pub mem_available: String,
    pub cpu: String,
}

/// The host's facts, now.
pub fn facts() -> HostFacts {
    imp::sysinfo::facts()
}

/// The host's TCP counter tables as it words them, where it keeps them: Linux's
/// `/proc/net/snmp` and `/proc/net/netstat` (the second empty when absent); `None` elsewhere.
pub fn tcp_tables() -> Option<(String, String)> {
    imp::sysinfo::tcp_tables()
}

/// This process's resident memory, in bytes, when the host says.
pub fn resident_bytes() -> Option<u64> {
    imp::sysinfo::resident_bytes()
}
