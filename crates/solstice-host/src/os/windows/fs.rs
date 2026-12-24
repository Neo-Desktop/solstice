//! Files on Windows: a lock is `LockFileEx`'s on one byte past any content; holes, modes, a
//! file's identity and a directory's sync the standard library's metadata does not carry.

use super::abi::*;
use std::fs::File;
use std::os::windows::io::AsRawHandle;

/// `LockFileEx`'s lock is the handle's.
pub(crate) const LOCKS_EXCLUDE_WITHIN_PROCESS: bool = true;

/// Windows keeps an open file's name, and so its directory, until the last handle closes.
pub(crate) const REMOVES_OPEN_FILES: bool = false;

/// A symbolic link on Windows takes the privilege to make one, or Developer Mode.
pub(crate) const ANYONE_LINKS: bool = false;

/// The byte the lock is taken on: far past any content.  Windows' byte-range locks are
/// mandatory -- a locked byte refuses every other handle's read and write -- where Unix's
/// `flock` is advisory; a lock on a byte no one reads or writes is advisory too.
const LOCK_OFFSET: (u32, u32) = (0xffff_fffe, 0x7fff_ffff);

fn lock_at() -> Overlapped {
    // SAFETY: `OVERLAPPED` is integers and a handle, for which all zeroes is a value.
    let mut o: Overlapped = unsafe { std::mem::zeroed() };
    (o.offset, o.offset_high) = LOCK_OFFSET;
    o
}

pub(crate) fn try_lock_exclusive(file: &File) -> crate::fs::LockAttempt {
    let mut o = lock_at();
    // SAFETY: an open file's handle, and an `OVERLAPPED` that lives through the call.
    if unsafe { LockFileEx(file.as_raw_handle(), LOCKFILE_EXCLUSIVE_LOCK | LOCKFILE_FAIL_IMMEDIATELY, 0, 1, 0, &mut o) } != 0 {
        return crate::fs::LockAttempt::Taken;
    }
    crate::fs::LockAttempt::refused(std::io::Error::last_os_error(), LOCK_UNSUPPORTED)
}

pub(crate) fn unlock(file: &File) {
    let mut o = lock_at();
    // SAFETY: as `try_lock_exclusive`.
    unsafe {
        UnlockFileEx(file.as_raw_handle(), 0, 1, 0, &mut o);
    }
}

/// A file NTFS keeps holes in (`FSCTL_SET_SPARSE`): NTFS keeps them in a sparse file only.  A
/// file system without sparse files (FAT) refuses it.
pub(crate) fn make_sparse(file: &File) -> std::io::Result<()> {
    let mut returned = 0u32;
    // SAFETY: an open file's handle; the control takes no input and gives no output, and
    // `returned` lives through the call.
    let ok = unsafe { DeviceIoControl(file.as_raw_handle(), FSCTL_SET_SPARSE, std::ptr::null(), 0, std::ptr::null_mut(), 0, &mut returned, std::ptr::null_mut()) };
    if ok == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// The ranges NTFS has allocated (`FSCTL_QUERY_ALLOCATED_RANGES`), asked again from the end of
/// the last one while it says there are more.  A file that is not sparse is one range, the
/// whole file; the rest of the file from where the file system cannot be asked (FAT; a handle
/// opened to write only, to which NTFS does not tell them).
pub(crate) fn data_extents(file: &File, size: u64) -> Vec<(u64, u64)> {
    const RANGES: usize = 64;
    let mut out = Vec::new();
    let mut pos: u64 = 0;
    while pos < size {
        let ask = FileAllocatedRangeBuffer { file_offset: pos as i64, length: (size - pos) as i64 };
        let mut got = [FileAllocatedRangeBuffer::default(); RANGES];
        let mut returned = 0u32;
        // SAFETY: an open file's handle; `ask` and `got` are of the sizes given and live
        // through the call, as does `returned`.
        let ok = unsafe {
            DeviceIoControl(
                file.as_raw_handle(),
                FSCTL_QUERY_ALLOCATED_RANGES,
                (&ask as *const FileAllocatedRangeBuffer).cast(),
                std::mem::size_of::<FileAllocatedRangeBuffer>() as u32,
                got.as_mut_ptr().cast(),
                std::mem::size_of_val(&got) as u32,
                &mut returned,
                std::ptr::null_mut(),
            )
        };
        let more = ok == 0 && std::io::Error::last_os_error().raw_os_error() == Some(ERROR_MORE_DATA);
        if ok == 0 && !more {
            out.push((pos, size));
            break;
        }
        let n = (returned as usize / std::mem::size_of::<FileAllocatedRangeBuffer>()).min(RANGES);
        for r in &got[..n] {
            let (start, end) = (r.file_offset as u64, (r.file_offset as u64).saturating_add(r.length as u64).min(size));
            if start < end {
                out.push((start, end));
            }
        }
        match got[..n].last() {
            Some(r) if more => pos = (r.file_offset + r.length) as u64,
            // all of it told -- or more said and none given, which cannot go on
            _ => break,
        }
    }
    out
}

/// What NTFS has allocated for the file (`GetFileInformationByHandleEx`'s standard
/// information): a sparse file's allocated ranges, a whole file's clusters.
pub(crate) fn allocated(file: &File) -> Option<u64> {
    let mut info = FileStandardInfo::default();
    // SAFETY: an open file's handle, and a live `FILE_STANDARD_INFO` of the size given.
    let ok = unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FILE_STANDARD_INFO_CLASS,
            (&mut info as *mut FileStandardInfo).cast(),
            std::mem::size_of::<FileStandardInfo>() as u32,
        )
    };
    (ok != 0).then_some(info.allocation_size as u64)
}

/// What the file system has allocated for the file at `path` (`GetCompressedFileSizeW`): a
/// sparse file's allocated ranges, a whole file's length, without opening it.
pub(crate) fn allocated_at(path: &std::path::Path) -> std::io::Result<u64> {
    use std::os::windows::ffi::OsStrExt;
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    let mut high = 0u32;
    // SAFETY: a NUL-terminated wide name, and a live word for the high half.
    let low = unsafe {
        SetLastError(0);
        GetCompressedFileSizeW(wide.as_ptr(), &mut high)
    };
    // all ones in the low half is an error only when Windows says one
    if low == INVALID_FILE_SIZE {
        let e = std::io::Error::last_os_error();
        if e.raw_os_error() != Some(0) {
            return Err(e);
        }
    }
    Ok((u64::from(high) << 32) | u64::from(low))
}

pub(crate) fn block_size(_meta: &std::fs::Metadata) -> Option<u64> {
    None
}

/// The volume's serial number and the file's ID on it: what the file system keeps of a file
/// whichever of its names it was opened by.  The ID is `GetFileInformationByHandleEx`'s 128-bit
/// one (`FileIdInfo`; ReFS's IDs take all of it), or where that is refused (FAT, an older
/// Windows) `GetFileInformationByHandle`'s 64-bit index, which on NTFS is the 128-bit ID's low
/// half.  The serial is the low 32 bits of the volume's, as `GetFileInformationByHandle` gives
/// it, either way.
pub(crate) fn identity(file: &File) -> Option<crate::fs::FileId> {
    let mut id = FileIdInfo::default();
    // SAFETY: an open file's handle, and a live `FILE_ID_INFO` of the size given.
    let ok = unsafe {
        GetFileInformationByHandleEx(file.as_raw_handle(), FILE_ID_INFO_CLASS, (&mut id as *mut FileIdInfo).cast(), std::mem::size_of::<FileIdInfo>() as u32)
    };
    if ok != 0 {
        let half = |b: &[u8]| u64::from_le_bytes(b.try_into().expect("8 bytes"));
        return Some(crate::fs::FileId {
            device: id.volume_serial_number & 0xffff_ffff,
            inode: half(&id.file_id[..8]),
            inode_high: half(&id.file_id[8..]),
        });
    }
    let mut info = ByHandleFileInformation::default();
    // SAFETY: an open file's handle, and a live `BY_HANDLE_FILE_INFORMATION` to fill.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return None;
    }
    Some(crate::fs::FileId {
        device: u64::from(info.volume_serial_number),
        inode: (u64::from(info.file_index_high) << 32) | u64::from(info.file_index_low),
        inode_high: 0,
    })
}

pub(crate) fn modified_ns(meta: &std::fs::Metadata) -> i64 {
    meta.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_nanos() as i64)
}

/// A file a user makes in their own directories is theirs alone by those directories' ACLs.
pub(crate) fn owner_only(_options: &mut std::fs::OpenOptions) {}

pub(crate) fn open_to_others(_meta: &std::fs::Metadata) -> Option<u32> {
    None
}

pub(crate) fn mode(_meta: &std::fs::Metadata) -> Option<u32> {
    None
}

pub(crate) fn set_mode(_path: &std::path::Path, _mode: u32) -> std::io::Result<()> {
    Err(std::io::Error::new(std::io::ErrorKind::Unsupported, "Windows keeps no permission bits"))
}

/// A link to a directory or a file, as `target` is (from the link's directory).  Windows lets
/// a user make one only with Developer Mode on, or as an administrator.
pub(crate) fn symlink(target: &std::path::Path, link: &std::path::Path) -> std::io::Result<()> {
    let resolved = link.parent().map_or_else(|| target.to_path_buf(), |d| d.join(target));
    if resolved.is_dir() {
        std::os::windows::fs::symlink_dir(target, link)
    } else {
        std::os::windows::fs::symlink_file(target, link)
    }
}

/// A file that names the target: a link needs a right a user mostly lacks (Developer Mode),
/// and a file is renamed over another the same way everywhere.
pub(crate) fn point(target: &str, at: &std::path::Path) -> std::io::Result<()> {
    std::fs::write(at, target)
}

pub(crate) fn read_pointer(at: &std::path::Path) -> Option<std::path::PathBuf> {
    if let Ok(target) = std::fs::read_link(at) {
        return Some(target);
    }
    let named = std::fs::read_to_string(at).ok()?;
    let named = named.trim();
    (!named.is_empty()).then(|| std::path::PathBuf::from(named))
}

pub(crate) fn name_from_bytes(_bytes: &[u8]) -> Option<std::ffi::OsString> {
    None
}

pub(crate) fn accepts_non_utf8_names() -> bool {
    false
}

/// NTFS journals a directory's entries; Windows opens no directory as a file to sync.
pub(crate) fn sync_dir(_dir: &std::path::Path) -> std::io::Result<()> {
    Ok(())
}

pub(crate) fn remove_tree(path: &std::path::Path) -> std::io::Result<()> {
    std::fs::remove_dir_all(path)
}

pub(crate) fn duplicate<T>(t: &T, std_clone: fn(&T) -> std::io::Result<T>) -> std::io::Result<T> {
    std_clone(t)
}
