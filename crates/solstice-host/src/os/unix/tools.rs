//! How a Unix host gets the programs the run uses: its package manager's.

use crate::tool::Tool;

/// What this family's own package manager is called, and its line for `package`.
pub(crate) fn remedy_with(install: &str, tool: Tool) -> String {
    let package = match tool {
        Tool::Bwrap => "bubblewrap",
        Tool::QemuImg | Tool::QemuIo => "qemu-utils (qemu-img on dnf)",
        other => other.program(),
    };
    format!("install it ({install} {package}) and put it on the search path")
}
