//! The host's programs the run uses, by name: one place says which, whether this host has
//! one, and -- when it cannot be run -- what this host lacks and how to get it.

use crate::os::imp;
use std::process::Command;

/// A program of the host's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tool {
    /// gzip, which a problem package is compressed with and a disc image may be.
    Gzip,
    /// bzip2, which a disc image may be compressed with.
    Bzip2,
    /// curl, which fetches a medium named by URL.
    Curl,
    /// tar, which reads an archive the tests check.
    Tar,
    /// bubblewrap, which gives a QA run a network of its own.
    Bwrap,
    /// qemu-img, which checks, converts and lists the snapshots of a qcow2 DASD image (the
    /// tests' second reader of what the machine writes).
    QemuImg,
    /// qemu-io, which reads and writes a qcow2 image byte by byte, as QEMU's block layer does
    /// (the tests' check of an image the machine wrote, from QEMU's side).
    QemuIo,
}

impl Tool {
    /// The program's name, as the host's search path finds it.
    pub fn program(self) -> &'static str {
        match self {
            Tool::Gzip => "gzip",
            Tool::Bzip2 => "bzip2",
            Tool::Curl => "curl",
            Tool::Tar => "tar",
            Tool::Bwrap => "bwrap",
            Tool::QemuImg => "qemu-img",
            Tool::QemuIo => "qemu-io",
        }
    }

    /// A command that runs it.
    pub fn command(self) -> Command {
        crate::process::program(self.program())
    }

    /// Whether the host's search path has it.
    pub fn found(self) -> bool {
        let file = format!("{}{}", self.program(), std::env::consts::EXE_SUFFIX);
        std::env::var_os("PATH").is_some_and(|path| std::env::split_paths(&path).any(|dir| dir.join(&file).is_file()))
    }

    /// Whether this host is expected to have it: its family ships it, or every install of the
    /// family the run supports has it.  Its absence there is a fault of the host, not its way.
    pub fn expected(self) -> bool {
        imp::tools::EXPECTED.contains(&self)
    }

    /// Why the program could not be run (`e`), and what to do on this host: in words, to end a
    /// sentence that names what needed it.
    pub fn cannot_run(self, e: &std::io::Error) -> String {
        let program = self.program();
        if e.kind() != std::io::ErrorKind::NotFound {
            return format!("the host's {program} cannot be run: {e}");
        }
        format!("this host has no {program}: {}", imp::tools::remedy(self))
    }
}
