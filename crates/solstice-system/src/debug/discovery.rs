//! Where a running machine's debugger endpoints are found: files in its session directory
//! (`sessions/current/gdb.port`, `debug.port`, `console.port`, `debug.token`), each its owner's
//! alone (mode
//! 0600), written by the server that binds and removed when the run ends; and the native API's
//! per-session token, random from the host's `/dev/urandom`.

use std::io::Write;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};

/// The file naming the GDB remote protocol's endpoint, `ADDRESS:PORT`.
pub const GDB_PORT_FILE: &str = "gdb.port";
/// The file naming the native API's endpoint.
pub const DEBUG_PORT_FILE: &str = "debug.port";
/// The file naming the CISC machine's debugger command line (the IMPI debugger's).
pub const CONSOLE_PORT_FILE: &str = "console.port";
/// The file holding the native API's token.
pub const TOKEN_FILE: &str = "debug.token";

/// What speaks on an endpoint: solstice's own debugger protocol, or GDB's remote protocol.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DebuggerKind {
    /// solstice's own: the PowerPC AS machine's native JSON API, or the CISC machine's IMPI
    /// debugger command line.
    Internal,
    /// The GDB remote protocol (`target remote`).
    Gdb,
}

impl DebuggerKind {
    pub const fn name(self) -> &'static str {
        match self {
            DebuggerKind::Internal => "internal",
            DebuggerKind::Gdb => "gdb",
        }
    }
}

/// Which endpoint.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Endpoint {
    /// The PowerPC AS machine's GDB remote protocol.
    Gdb,
    /// The PowerPC AS machine's native JSON API (`solstice debug DIR`).
    Api,
    /// The CISC machine's IMPI debugger command line (`[debug] console_listen`, or the
    /// postmortem's).
    Console,
}

impl Endpoint {
    /// Every endpoint, in the order their files are listed.
    pub const ALL: [Endpoint; 3] = [Endpoint::Gdb, Endpoint::Api, Endpoint::Console];

    pub fn file(self) -> &'static str {
        match self {
            Endpoint::Gdb => GDB_PORT_FILE,
            Endpoint::Api => DEBUG_PORT_FILE,
            Endpoint::Console => CONSOLE_PORT_FILE,
        }
    }

    /// What speaks on it: only `gdb.port` names a GDB endpoint.
    pub fn kind(self) -> DebuggerKind {
        match self {
            Endpoint::Gdb => DebuggerKind::Gdb,
            Endpoint::Api | Endpoint::Console => DebuggerKind::Internal,
        }
    }
}

/// Write `contents` to `path` as its owner's alone: written to a temporary file made with mode
/// 0600 beside it, then renamed over it, so a reader never sees a part or a wider mode.
pub fn write_private(path: &Path, contents: &str) -> std::io::Result<()> {
    let tmp = path.with_extension("tmp");
    let _ = std::fs::remove_file(&tmp);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    solstice_host::fs::owner_only(&mut options);
    let mut f = options.open(&tmp)?;
    f.write_all(contents.as_bytes())?;
    f.sync_all()?;
    drop(f);
    std::fs::rename(&tmp, path)
}

/// Name the endpoint a server bound, in the session directory `session`.
pub fn publish(session: &Path, endpoint: Endpoint, addr: SocketAddr) -> std::io::Result<PathBuf> {
    let path = session.join(endpoint.file());
    write_private(&path, &format!("{addr}\n"))?;
    Ok(path)
}

/// The endpoints' and the token's files go (the run ended).
pub fn withdraw(session: &Path) {
    for f in [GDB_PORT_FILE, DEBUG_PORT_FILE, CONSOLE_PORT_FILE, TOKEN_FILE] {
        let _ = std::fs::remove_file(session.join(f));
    }
}

/// A new token: 32 of the host's random bytes, in hex.
pub fn new_token() -> std::io::Result<String> {
    let mut bytes = [0u8; 32];
    solstice_host::random::fill(&mut bytes)?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

/// The run's token: read from `file` when it holds one, else new (and written there, mode 0600,
/// when a file is named).
pub fn load_or_create_token(file: Option<&Path>) -> Result<String, String> {
    if let Some(path) = file {
        if let Ok(text) = std::fs::read_to_string(path) {
            let token = text.trim().to_string();
            if token.len() < 16 || token.contains(char::is_whitespace) {
                return Err(format!("{}: a token is one word of at least 16 characters", path.display()));
            }
            return Ok(token);
        }
    }
    let token = new_token().map_err(|e| format!("{}: {e}", solstice_host::random::SOURCE))?;
    if let Some(path) = file {
        write_private(path, &format!("{token}\n")).map_err(|e| format!("{}: {e}", path.display()))?;
    }
    Ok(token)
}

/// Whether `given` is `token`, compared in time that does not depend on where they differ.
pub fn token_matches(token: &str, given: &str) -> bool {
    let (a, b) = (token.as_bytes(), given.as_bytes());
    let mut diff = (a.len() ^ b.len()) as u8 | u8::from(a.len() != b.len());
    for (i, x) in a.iter().enumerate() {
        diff |= x ^ b.get(i).copied().unwrap_or(0);
    }
    diff == 0
}

/// A client's side: the endpoint the running machine in `machine` names (its current session).
pub fn endpoint_of(machine: &Path, endpoint: Endpoint) -> Result<SocketAddr, String> {
    let session = crate::session::current(machine).ok_or_else(|| format!("{}: no session", machine.display()))?;
    let path = session.join(endpoint.file());
    let text = std::fs::read_to_string(&path).map_err(|_| format!("{}: the run serves no such endpoint", path.display()))?;
    text.lines().next().and_then(|l| l.trim().parse().ok()).ok_or_else(|| format!("{}: not an ADDRESS:PORT", path.display()))
}

/// A client's side: every endpoint the running machine in `machine` names, with what speaks on
/// it ([`Endpoint::kind`]); empty when it serves none.
pub fn endpoints_of(machine: &Path) -> Vec<(Endpoint, SocketAddr)> {
    Endpoint::ALL.into_iter().filter_map(|e| endpoint_of(machine, e).ok().map(|a| (e, a))).collect()
}

/// A client's side: the token the running machine in `machine` keeps.
pub fn token_of(machine: &Path) -> Result<String, String> {
    let session = crate::session::current(machine).ok_or_else(|| format!("{}: no session", machine.display()))?;
    let path = session.join(TOKEN_FILE);
    std::fs::read_to_string(&path).map(|t| t.trim().to_string()).map_err(|e| format!("{}: {e}", path.display()))
}
