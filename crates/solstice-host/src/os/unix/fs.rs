//! An advisory lock (`flock`), and a sparse file's extents (`lseek`'s SEEK_DATA and SEEK_HOLE,
//! where the family has them).

use super::ffi;
use crate::os::abi::{ENXIO, LOCK_EX, LOCK_NB, LOCK_UN, LOCK_UNSUPPORTED, SEEK_DATA_HOLE};
use std::fs::File;
use std::os::unix::io::AsRawFd;

/// `flock`'s lock is the open file's.
#[allow(dead_code)] // AIX's lock is the process's
pub(crate) const LOCKS_EXCLUDE_WITHIN_PROCESS: bool = true;

/// A Unix host removes a name while the file is open.
pub(crate) const REMOVES_OPEN_FILES: bool = true;

/// Any user of a Unix host may make a symbolic link.
pub(crate) const ANYONE_LINKS: bool = true;

pub(crate) fn try_lock_exclusive(file: &File) -> crate::fs::LockAttempt {
    // SAFETY: the descriptor is an open file's, and flock reads no memory of ours.
    if unsafe { ffi::flock(file.as_raw_fd(), LOCK_EX | LOCK_NB) } == 0 {
        return crate::fs::LockAttempt::Taken;
    }
    crate::fs::LockAttempt::refused(std::io::Error::last_os_error(), LOCK_UNSUPPORTED)
}

pub(crate) fn unlock(file: &File) {
    // SAFETY: as `try_lock_exclusive`.
    unsafe {
        ffi::flock(file.as_raw_fd(), LOCK_UN);
    }
}

pub(crate) fn data_extents(file: &File, size: u64) -> Vec<(u64, u64)> {
    let Some((seek_data, seek_hole)) = SEEK_DATA_HOLE else {
        // the family cannot tell a hole: every byte may hold data
        return if size > 0 { vec![(0, size)] } else { Vec::new() };
    };
    let fd = file.as_raw_fd();
    let mut out = Vec::new();
    let mut pos: u64 = 0;
    while pos < size {
        // SAFETY: the descriptor is an open file's, and lseek reads no memory of ours.
        let start = unsafe { ffi::lseek(fd, pos as i64, seek_data) };
        if start < 0 {
            // ENXIO: SEEK_DATA past the last data -- there is none
            if std::io::Error::last_os_error().raw_os_error() != Some(ENXIO) {
                out.push((pos, size));
            }
            break;
        }
        // SAFETY: as above.
        let end = unsafe { ffi::lseek(fd, start, seek_hole) };
        if end < 0 {
            out.push((start as u64, size));
            break;
        }
        out.push((start as u64, (end as u64).min(size)));
        pos = end as u64;
    }
    out
}

/// A Unix file keeps its holes by itself; where the file system keeps none (IBM i's root),
/// there is nothing to ask for.
pub(crate) fn make_sparse(_file: &File) -> std::io::Result<()> {
    Ok(())
}

pub(crate) fn allocated(file: &File) -> Option<u64> {
    use std::os::unix::fs::MetadataExt;
    Some(file.metadata().ok()?.blocks() * 512)
}

pub(crate) fn allocated_at(path: &std::path::Path) -> std::io::Result<u64> {
    use std::os::unix::fs::MetadataExt;
    Ok(std::fs::metadata(path)?.blocks() * 512)
}

pub(crate) fn identity(file: &File) -> Option<crate::fs::FileId> {
    use std::os::unix::fs::MetadataExt;
    let meta = file.metadata().ok()?;
    Some(crate::fs::FileId { device: meta.dev(), inode: meta.ino(), inode_high: 0 })
}

pub(crate) fn modified_ns(meta: &std::fs::Metadata) -> i64 {
    use std::os::unix::fs::MetadataExt;
    meta.mtime() * 1_000_000_000 + meta.mtime_nsec()
}

pub(crate) fn owner_only(options: &mut std::fs::OpenOptions) {
    use std::os::unix::fs::OpenOptionsExt;
    options.mode(0o600);
}

pub(crate) fn open_to_others(meta: &std::fs::Metadata) -> Option<u32> {
    use std::os::unix::fs::PermissionsExt;
    let mode = meta.permissions().mode() & 0o777;
    (mode & 0o077 != 0).then_some(mode)
}

pub(crate) fn mode(meta: &std::fs::Metadata) -> Option<u32> {
    use std::os::unix::fs::PermissionsExt;
    Some(meta.permissions().mode() & 0o777)
}

pub(crate) fn set_mode(path: &std::path::Path, mode: u32) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
}

pub(crate) fn symlink(target: &std::path::Path, link: &std::path::Path) -> std::io::Result<()> {
    std::os::unix::fs::symlink(target, link)
}

pub(crate) fn name_from_bytes(bytes: &[u8]) -> Option<std::ffi::OsString> {
    use std::os::unix::ffi::OsStringExt;
    Some(std::ffi::OsString::from_vec(bytes.to_vec()))
}

pub(crate) fn accepts_non_utf8_names() -> bool {
    crate::os::abi::NON_UTF8_NAMES
}

pub(crate) fn block_size(meta: &std::fs::Metadata) -> Option<u64> {
    use std::os::unix::fs::MetadataExt;
    Some(meta.blksize())
}

#[allow(dead_code)] // AIX syncs its own way
pub(crate) fn sync_dir(dir: &std::path::Path) -> std::io::Result<()> {
    File::open(dir)?.sync_all()
}

/// The standard library's removal, which these families take.
#[allow(dead_code)] // AIX removes its own way
pub(crate) fn remove_tree(path: &std::path::Path) -> std::io::Result<()> {
    std::fs::remove_dir_all(path)
}

/// The standard library's copy, which these families take.
#[allow(dead_code)] // AIX copies its own way
pub(crate) fn duplicate<T>(t: &T, std_clone: fn(&T) -> std::io::Result<T>) -> std::io::Result<T> {
    std_clone(t)
}

pub(crate) fn point(target: &str, at: &std::path::Path) -> std::io::Result<()> {
    std::os::unix::fs::symlink(target, at)
}

pub(crate) fn read_pointer(at: &std::path::Path) -> Option<std::path::PathBuf> {
    std::fs::read_link(at).ok()
}
