//! Random bytes: the kernel's `/dev/urandom`.

use std::io::Read;

pub(crate) fn fill(bytes: &mut [u8]) -> std::io::Result<()> {
    std::fs::File::open("/dev/urandom")?.read_exact(bytes)
}

pub(crate) const SOURCE: &str = "/dev/urandom";
