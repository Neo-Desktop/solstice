//! Windows: Win32 by hand (kernel32, iphlpapi, bcrypt), 64-bit.  The LAN port's wire is a
//! TAP-Windows6 adapter (`tap`); what is around it -- an address for the host, Windows' NAT, a
//! bridge to a physical network -- is set up once by an administrator
//! (docs/windows-networking.md).

pub(crate) mod abi;
pub(crate) mod fs;
mod misc;
pub(crate) mod process;
pub(crate) mod tap;
pub(crate) mod term;
pub(crate) mod time;
pub(crate) mod user;

pub(crate) mod imp {
    pub(crate) use super::misc::{dylib, platform, random, sockets, sysinfo, thread};
    pub(crate) use super::{fs, process, term, time, user};
    pub(crate) use super::super::no_hugepages as memory;
    pub(crate) mod display {
        // The desktop of the session the process runs in, which every login has.
        pub(crate) const VARIABLES: &[&str] = &[];
        /// A window's menus are in the window.
        pub(crate) const DESKTOP_MENU_BAR: bool = false;

        /// No icon is the application's to set here.
        pub(crate) fn set_application_icon(_png: &[u8]) -> Result<(), String> {
            Ok(())
        }

        pub(crate) fn windowed() -> Result<(), String> {
            Ok(())
        }

        pub(crate) fn reachable_from(_get: &dyn Fn(&str) -> Option<String>) -> Result<(), String> {
            Ok(())
        }
    }
    pub(crate) mod tools {
        use crate::tool::Tool;
        /// Windows ships curl.exe and tar.exe; no gzip or bzip2.
        pub(crate) const EXPECTED: &[Tool] = &[Tool::Curl, Tool::Tar];
        pub(crate) fn remedy(tool: Tool) -> String {
            match tool {
                Tool::Bwrap => "bubblewrap is Linux's; Windows has none".to_string(),
                Tool::QemuImg | Tool::QemuIo => format!("install QEMU for Windows and put its directory ({}.exe) on the search path", tool.program()),
                // Windows 10 1803 and later ship curl.exe and tar.exe in System32
                Tool::Curl | Tool::Tar => format!("Windows ships {}.exe in System32 (Windows 10 1803 and later): put it on the search path", tool.program()),
                Tool::Gzip | Tool::Bzip2 => format!(
                    "Windows ships no {}: install one (from the GnuWin32 or Git for Windows tools) and put it on the search path, or give the file uncompressed",
                    tool.program()
                ),
            }
        }
    }
    pub(crate) mod net {
        use crate::net::Wire;
        pub(crate) use super::super::super::no_vmnet as vmnet;
        pub(crate) use super::super::tap;

        pub(crate) const WIRES: &[Wire] = &[Wire::Tap];

        /// Windows retries the SYN a closed port's reset answered: a refusal takes about two
        /// seconds, and a third covers it.
        pub(crate) const REFUSAL: std::time::Duration = std::time::Duration::from_secs(3);

        /// Windows takes every 127/8 address as its loopback.
        pub(crate) const LOOPBACK_NET: bool = true;

        pub(crate) fn no_network() -> Option<String> {
            None
        }
    }
}
