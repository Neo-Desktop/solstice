//! Files on AIX: the Unix calls, but for a descriptor's copy, a directory's sync and a tree's removal.

pub(crate) use super::super::unix::fs::{
    accepts_non_utf8_names, allocated, allocated_at, ANYONE_LINKS, REMOVES_OPEN_FILES, block_size, data_extents, identity, make_sparse, mode, modified_ns,
    name_from_bytes, open_to_others, owner_only, point, read_pointer, set_mode, symlink, try_lock_exclusive, unlock,
};
use super::abi::{EINVAL, ENOTDIR, FD_CLOEXEC, F_SETFD};

/// AIX's `flock` is `fcntl`'s record lock, the process's: a second open in the process takes it
/// again, and closing any of the process's descriptors of the file releases it.
pub(crate) const LOCKS_EXCLUDE_WITHIN_PROCESS: bool = false;
use crate::os::unix::{ffi, os_error};
use std::os::unix::io::{AsRawFd, FromRawFd};

/// A directory's sync: PASE refuses `fsync` on a directory (EINVAL), which is no failure of the
/// write it was to make safe -- there is nothing to ask there.
pub(crate) fn sync_dir(dir: &std::path::Path) -> std::io::Result<()> {
    match std::fs::File::open(dir)?.sync_all() {
        Err(e) if e.raw_os_error() == Some(EINVAL) => Ok(()),
        other => other,
    }
}

/// A copy of the descriptor: `dup`, then close-on-exec set on it.  The standard library asks
/// `fcntl(F_DUPFD_CLOEXEC)`, which PASE refuses (EINVAL); this way is AIX's and PASE's both.
pub(crate) fn duplicate<T: AsRawFd + FromRawFd>(t: &T, _std_clone: fn(&T) -> std::io::Result<T>) -> std::io::Result<T> {
    extern "C" {
        fn dup(fd: std::os::raw::c_int) -> std::os::raw::c_int;
    }
    // SAFETY: dup and fcntl read no memory of ours; the new descriptor is ours alone, and
    // closed if it cannot be marked.
    unsafe {
        let d = dup(t.as_raw_fd());
        if d < 0 {
            return Err(os_error());
        }
        if ffi::fcntl(d, F_SETFD, FD_CLOEXEC) < 0 {
            let e = os_error();
            ffi::close(d);
            return Err(e);
        }
        Ok(T::from_raw_fd(d))
    }
}

/// A tree's removal, walked by each entry's own metadata: PASE opens a file with `O_DIRECTORY`
/// as if it were a directory, which the standard library's `remove_dir_all` takes for one (and
/// then fails on, ENOTDIR).  A symbolic link is removed, never followed.
pub(crate) fn remove_tree(path: &std::path::Path) -> std::io::Result<()> {
    let meta = std::fs::symlink_metadata(path)?;
    if meta.file_type().is_symlink() {
        return std::fs::remove_file(path);
    }
    if !meta.is_dir() {
        return Err(std::io::Error::from_raw_os_error(ENOTDIR));
    }
    remove_entries(path)?;
    std::fs::remove_dir(path)
}

fn remove_entries(dir: &std::path::Path) -> std::io::Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let path = entry?.path();
        match std::fs::symlink_metadata(&path) {
            Ok(meta) if meta.is_dir() => {
                remove_entries(&path)?;
                std::fs::remove_dir(&path)?;
            }
            Ok(_) => std::fs::remove_file(&path)?,
            // gone already: what was to be removed is
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}
