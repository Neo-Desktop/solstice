//! AIX, and IBM i's PASE -- AIX's runtime on OS/400, its variant, which the program tells apart
//! when it runs (`uname`: "OS400").  The POSIX calls (`os/unix`) with AIX's numbers, but for
//! a descriptor's copy, a directory's sync, a tree's removal and a timed park, which PASE takes
//! otherwise.  The panel is the terminal's: no window toolkit is looked for.  No wire for the
//! LAN port: neither AIX's own TAP driver nor any on PASE is carried yet.

pub(crate) mod abi;
pub(crate) mod fs;
pub(crate) mod platform;
pub(crate) mod thread;

pub(crate) mod imp {
    pub(crate) use super::super::unix::{dylib, sockets, process, random, sysinfo, term, time, user};
    pub(crate) use super::{fs, platform, thread};
    pub(crate) use super::super::no_hugepages as memory;
    pub(crate) mod display {
        // The panel on AIX and IBM i is the terminal's alone, as it is on macOS.
        pub(crate) use super::super::super::no_window::{reachable_from, set_application_icon, DESKTOP_MENU_BAR, VARIABLES};

        pub(crate) fn windowed() -> Result<(), String> {
            let host = if crate::platform::current().is_os400() { "IBM i" } else { "AIX" };
            Err(super::super::super::no_window::refusal(host))
        }
    }
    pub(crate) mod tools {
        use crate::tool::Tool;
        /// AIX and IBM i ship tar; the others come from their open source packages.
        pub(crate) const EXPECTED: &[Tool] = &[Tool::Tar];
        pub(crate) fn remedy(tool: Tool) -> String {
            remedy_on(crate::platform::current().is_os400(), tool)
        }

        /// [`remedy`] on AIX, or on IBM i's PASE (`os400`).
        pub(super) fn remedy_on(os400: bool, tool: Tool) -> String {
            match tool {
                Tool::Bwrap => "bubblewrap is Linux's; AIX has none".to_string(),
                _ if os400 => format!(
                    "install it (IBM i's open source packages: yum install {}) and put /QOpenSys/pkgs/bin on the search path",
                    tool.program()
                ),
                _ => super::super::super::unix::tools::remedy_with("the AIX Toolbox: dnf install", tool),
            }
        }
    }
    pub(crate) mod net {
        use crate::net::Wire;
        pub(crate) use super::super::super::no_tap as tap;
        pub(crate) use super::super::super::no_vmnet as vmnet;
        pub(crate) use super::super::super::unix::net::REFUSAL;

        pub(crate) const WIRES: &[Wire] = &[];

        /// The loopback interface carries 127.0.0.1 alone: no other 127/8 address is the
        /// host's to bind.
        pub(crate) const LOOPBACK_NET: bool = false;

        pub(crate) fn no_network() -> Option<String> {
            Some(no_network_on(crate::platform::current().is_os400()))
        }

        /// Why AIX, or IBM i's PASE (`os400`), carries no wire.
        pub(super) fn no_network_on(os400: bool) -> String {
            if os400 {
                "this host is IBM i (OS/400) PASE, which has no TAP device for the LAN port's wire -- run the machine on a Linux \
                 host (TAP) or on macOS (vmnet) to give it one"
                    .to_string()
            } else {
                "this host is AIX, and Solstice has no AIX network backend yet (AIX's /dev/tap is not supported) -- run the \
                 machine on a Linux host (TAP) or on macOS (vmnet) to give it one"
                    .to_string()
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use crate::tool::Tool;

        #[test]
        fn aix_and_ibm_i_each_name_their_own_packages_and_lack_of_a_wire() {
            assert_eq!(super::tools::remedy_on(false, Tool::Bwrap), "bubblewrap is Linux's; AIX has none");
            assert_eq!(super::tools::remedy_on(true, Tool::Bwrap), "bubblewrap is Linux's; AIX has none");
            assert_eq!(
                super::tools::remedy_on(false, Tool::Curl),
                "install it (the AIX Toolbox: dnf install curl) and put it on the search path"
            );
            assert_eq!(
                super::tools::remedy_on(true, Tool::Curl),
                "install it (IBM i's open source packages: yum install curl) and put /QOpenSys/pkgs/bin on the search path"
            );
            assert!(super::net::no_network_on(false).starts_with("this host is AIX, and Solstice has no AIX network backend yet"));
            assert!(super::net::no_network_on(true).starts_with("this host is IBM i (OS/400) PASE, which has no TAP device"));
            for os400 in [false, true] {
                assert!(super::net::no_network_on(os400).ends_with("run the machine on a Linux host (TAP) or on macOS (vmnet) to give it one"));
            }
        }
    }
}
