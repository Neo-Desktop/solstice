//! What a Unix host says of itself: its kernel (`uname -srm`), and -- where it keeps a `/proc`
//! as Linux does -- its load, its memory, its processor and this process's resident memory.
//! Where there is no `/proc` those are empty.

use crate::sysinfo::HostFacts;

fn read(p: &str) -> String {
    std::fs::read_to_string(p).unwrap_or_default()
}

fn first(text: &str, key: &str) -> String {
    text.lines().find(|l| l.starts_with(key)).and_then(|l| l.split(':').nth(1)).map(|v| v.trim().to_string()).unwrap_or_default()
}

pub(crate) fn facts() -> HostFacts {
    let meminfo = read("/proc/meminfo");
    HostFacts {
        kernel: crate::process::program("uname").arg("-srm").output().ok().map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).unwrap_or_default(),
        loadavg: read("/proc/loadavg").trim().to_string(),
        mem_total: first(&meminfo, "MemTotal"),
        mem_available: first(&meminfo, "MemAvailable"),
        cpu: first(&read("/proc/cpuinfo"), "model name"),
    }
}

pub(crate) fn tcp_tables() -> Option<(String, String)> {
    Some((std::fs::read_to_string("/proc/net/snmp").ok()?, read("/proc/net/netstat")))
}

pub(crate) fn resident_bytes() -> Option<u64> {
    resident_in(&std::fs::read("/proc/self/status").ok()?)
}

/// The resident memory a `/proc/<pid>/status` gives (its `VmRSS`, in kB): the kernel's own
/// count, whatever its page size.
fn resident_in(status: &[u8]) -> Option<u64> {
    let text = String::from_utf8_lossy(status);
    let kb = first(&text, "VmRSS:");
    kb.strip_suffix("kB")?.trim().parse::<u64>().ok().map(|kb| kb * 1024)
}

#[cfg(test)]
mod tests {
    #[test]
    fn resident_memory_is_the_status_vmrss_in_bytes() {
        let status = b"Name:\tsolstice\nVmPeak:\t  999 kB\nVmRSS:\t   12345 kB\nRssAnon:\t 1 kB\n";
        assert_eq!(super::resident_in(status), Some(12345 * 1024));
        assert_eq!(super::resident_in(b"Name:\tx\n"), None, "no VmRSS line");
        assert_eq!(super::resident_in(&[0, 1, 2, 0xff]), None, "a binary status (AIX's)");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn this_process_has_resident_memory() {
        assert!(super::resident_bytes().is_some_and(|b| b > 0));
    }
}
