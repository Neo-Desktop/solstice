//! Linux, on every CPU it is built for: the POSIX calls (`os/unix`) with Linux's numbers, and
//! the TUN/TAP driver as the wire.

pub(crate) mod abi;
pub(crate) mod memory;
pub(crate) mod tap;
pub(crate) mod thread;

pub(crate) mod imp {
    pub(crate) use super::super::unix::{display, dylib, sockets, fs, process, random, sysinfo, term, time, user};
    pub(crate) use super::{memory, thread};
    pub(crate) mod tools {
        use crate::tool::Tool;
        /// A Linux install the run supports has all but bubblewrap.
        pub(crate) const EXPECTED: &[Tool] = &[Tool::Gzip, Tool::Bzip2, Tool::Curl, Tool::Tar];
        pub(crate) fn remedy(tool: Tool) -> String {
            super::super::super::unix::tools::remedy_with("e.g. sudo apt install, or sudo dnf install", tool)
        }
    }
    pub(crate) mod platform {
        pub(crate) fn detect() -> crate::platform::Platform {
            super::super::super::unix::platform::detect_as(crate::platform::Family::Linux)
        }
    }
    pub(crate) mod net {
        use crate::net::Wire;
        pub(crate) use super::super::super::no_vmnet as vmnet;
        pub(crate) use super::super::super::unix::net::{no_network, REFUSAL};
        pub(crate) use super::super::tap;

        pub(crate) const WIRES: &[Wire] = &[Wire::Tap];

        /// Linux routes the whole of 127/8 to the loopback interface.
        pub(crate) const LOOPBACK_NET: bool = true;
    }
}
