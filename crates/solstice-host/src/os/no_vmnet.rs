//! A family without Apple's vmnet: a vmnet wire is refused, in words that say so.

use crate::net::vmnet::{OpenError, Request};
use crate::net::EthernetPort;

pub(crate) fn open(request: &Request<'_>) -> Result<(Box<dyn EthernetPort>, String), OpenError> {
    Err(OpenError { message: format!("vmnet {} needs macOS", request.mode), permission: false, collision: false })
}

#[cfg(test)]
mod tests {
    use crate::net::vmnet::{Mode, Request};

    #[test]
    fn a_vmnet_wire_is_refused_as_macos_alone() {
        for (mode, words) in [(Mode::Shared, "vmnet shared needs macOS"), (Mode::HostOnly, "vmnet host-only needs macOS"), (Mode::Bridged, "vmnet bridged needs macOS")] {
            let Err(e) = super::open(&Request { mode, ..Request::default() }) else { panic!("vmnet {mode} opened") };
            assert_eq!(e.message, words);
            assert!(!e.permission && !e.collision);
        }
    }
}
