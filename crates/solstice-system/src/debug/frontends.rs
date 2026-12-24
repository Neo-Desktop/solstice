//! The debugger's endpoints started when power is applied: each server binds its address,
//! names it in the session ([`super::discovery::publish`]) and serves its clients on threads of
//! its own through a [`super::DebugHandle`].  A server's `start` is called from [`start`].

use std::path::Path;

use super::{DebugHandle, DebugOptions, Frontend};

/// Start the servers `options` names, for the run whose session directory is `session`;
/// `say` takes the lines they say of themselves.  An endpoint that cannot be served refuses the
/// boot.
pub fn start(options: &DebugOptions, handle: &DebugHandle, session: &Path, say: &mut dyn FnMut(&str)) -> Result<Vec<Box<dyn Frontend>>, String> {
    let mut started: Vec<Box<dyn Frontend>> = Vec::new();
    if let Some(addr) = options.gdb_listen {
        started.push(Box::new(super::gdb::start(addr, handle, session, say)?));
    }
    if let Some(addr) = options.api_listen {
        let server = super::native::server::NativeServer::start(addr, options.allow_remote, handle, session)?;
        say(&format!("DEBUG| native endpoint {} (newline-delimited JSON; token in {})", server.addr(), super::discovery::TOKEN_FILE));
        started.push(Box::new(server));
    }
    Ok(started)
}
