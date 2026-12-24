//! Windows's structures, numbers and functions (the Windows SDK's headers: winbase.h,
//! winioctl.h, consoleapi.h, wincon.h, processthreadsapi.h, synchapi.h, timezoneapi.h,
//! libloaderapi.h, psapi.h, bcrypt.h, netioapi.h, ifdef.h; TAP-Windows6's tap-windows.h), for
//! 64-bit Windows.

// A family's numbers are listed whole; a build (a feature, a CPU) uses some of them.
#![allow(dead_code)]

use std::os::raw::{c_char, c_void};

pub(crate) type Handle = *mut c_void;
pub(crate) type Bool = i32;

pub(crate) const LOCKFILE_FAIL_IMMEDIATELY: u32 = 0x1;
pub(crate) const LOCKFILE_EXCLUSIVE_LOCK: u32 = 0x2;

/// `OVERLAPPED`, its offset union as the two offsets.
#[repr(C)]
pub(crate) struct Overlapped {
    pub(crate) internal: usize,
    pub(crate) internal_high: usize,
    pub(crate) offset: u32,
    pub(crate) offset_high: u32,
    pub(crate) event: Handle,
}

/// `BY_HANDLE_FILE_INFORMATION`, its three `FILETIME`s as pairs of words.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(crate) struct ByHandleFileInformation {
    pub(crate) file_attributes: u32,
    pub(crate) times: [u32; 6],
    pub(crate) volume_serial_number: u32,
    pub(crate) file_size_high: u32,
    pub(crate) file_size_low: u32,
    pub(crate) number_of_links: u32,
    pub(crate) file_index_high: u32,
    pub(crate) file_index_low: u32,
}

// a file system's controls (winioctl.h)
pub(crate) const FSCTL_SET_SPARSE: u32 = 0x0009_00C4;
pub(crate) const FSCTL_QUERY_ALLOCATED_RANGES: u32 = 0x0009_40CF;
pub(crate) const ERROR_MORE_DATA: i32 = 234;

/// `FILE_ALLOCATED_RANGE_BUFFER`: a range of a file, asked about or allocated.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(crate) struct FileAllocatedRangeBuffer {
    pub(crate) file_offset: i64,
    pub(crate) length: i64,
}

/// `FileStandardInfo`, of `FILE_INFO_BY_HANDLE_CLASS`.
pub(crate) const FILE_STANDARD_INFO_CLASS: i32 = 1;

/// `FILE_STANDARD_INFO`.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(crate) struct FileStandardInfo {
    pub(crate) allocation_size: i64,
    pub(crate) end_of_file: i64,
    pub(crate) number_of_links: u32,
    pub(crate) delete_pending: u8,
    pub(crate) directory: u8,
}

/// What `GetCompressedFileSizeW` answers in the low half on an error (winbase.h).
pub(crate) const INVALID_FILE_SIZE: u32 = 0xFFFF_FFFF;

/// `FileIdInfo`, of `FILE_INFO_BY_HANDLE_CLASS`.
pub(crate) const FILE_ID_INFO_CLASS: i32 = 18;

/// `FILE_ID_INFO`: the volume's 64-bit serial number and the file's 128-bit ID on it
/// (`FILE_ID_128`, 16 bytes, its low half first).
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(crate) struct FileIdInfo {
    pub(crate) volume_serial_number: u64,
    pub(crate) file_id: [u8; 16],
}

const _: () = assert!(std::mem::size_of::<FileIdInfo>() == 24);

pub(crate) const STD_INPUT_HANDLE: u32 = -10i32 as u32;
pub(crate) const STD_OUTPUT_HANDLE: u32 = -11i32 as u32;
pub(crate) const INVALID_HANDLE_VALUE: isize = -1;

// console input modes
pub(crate) const ENABLE_PROCESSED_INPUT: u32 = 0x1;
pub(crate) const ENABLE_LINE_INPUT: u32 = 0x2;
pub(crate) const ENABLE_ECHO_INPUT: u32 = 0x4;
pub(crate) const ENABLE_VIRTUAL_TERMINAL_INPUT: u32 = 0x200;
// console output modes
pub(crate) const ENABLE_VIRTUAL_TERMINAL_PROCESSING: u32 = 0x4;

/// A terminal's mode: the console's input mode, the screen's output mode (`None` when the
/// standard output is no console), and in a raw mode how long a read waits for a key (tenths
/// of a second): the console keeps no such wait itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Termios {
    pub(crate) input: u32,
    pub(crate) output: Option<u32>,
    pub(crate) wait_tenths: u8,
}

pub(crate) const KEY_EVENT: u16 = 0x0001;
pub(crate) const WAIT_OBJECT_0: u32 = 0;
pub(crate) const WAIT_TIMEOUT: u32 = 0x102;
pub(crate) const INFINITE: u32 = 0xFFFF_FFFF;
pub(crate) const CREATE_WAITABLE_TIMER_HIGH_RESOLUTION: u32 = 0x2;
pub(crate) const TIMER_ALL_ACCESS: u32 = 0x001F_0003;

/// `INPUT_RECORD`: the event's type, and its record (a `KEY_EVENT_RECORD` for a key: `bKeyDown`
/// in the first word, `wRepeatCount` the low half of the second, `uChar` the high half of the
/// third).
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(crate) struct InputRecord {
    pub(crate) event_type: u16,
    pub(crate) event: [u32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(crate) struct Coord {
    pub(crate) x: i16,
    pub(crate) y: i16,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(crate) struct SmallRect {
    pub(crate) left: i16,
    pub(crate) top: i16,
    pub(crate) right: i16,
    pub(crate) bottom: i16,
}

/// `CONSOLE_SCREEN_BUFFER_INFO`.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(crate) struct ConsoleScreenBufferInfo {
    pub(crate) size: Coord,
    pub(crate) cursor_position: Coord,
    pub(crate) attributes: u16,
    pub(crate) window: SmallRect,
    pub(crate) maximum_window_size: Coord,
}

pub(crate) const CTRL_C_EVENT: u32 = 0;
pub(crate) const CTRL_BREAK_EVENT: u32 = 1;
pub(crate) const CTRL_CLOSE_EVENT: u32 = 2;
pub(crate) const CTRL_LOGOFF_EVENT: u32 = 5;
pub(crate) const CTRL_SHUTDOWN_EVENT: u32 = 6;
pub(crate) const CREATE_NEW_PROCESS_GROUP: u32 = 0x200;
pub(crate) const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
pub(crate) const SYNCHRONIZE: u32 = 0x0010_0000;

/// `SYSTEMTIME`.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(crate) struct SystemTime {
    pub(crate) year: u16,
    pub(crate) month: u16,
    pub(crate) day_of_week: u16,
    pub(crate) day: u16,
    pub(crate) hour: u16,
    pub(crate) minute: u16,
    pub(crate) second: u16,
    pub(crate) milliseconds: u16,
}

/// `DYNAMIC_TIME_ZONE_INFORMATION` (timezoneapi.h): the zone's offsets and dates, and the name
/// of its key, by which Windows finds the rules of each year.
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct DynamicTimeZoneInformation {
    pub(crate) bias: i32,
    pub(crate) standard_name: [u16; 32],
    pub(crate) standard_date: SystemTime,
    pub(crate) standard_bias: i32,
    pub(crate) daylight_name: [u16; 32],
    pub(crate) daylight_date: SystemTime,
    pub(crate) daylight_bias: i32,
    pub(crate) time_zone_key_name: [u16; 128],
    pub(crate) dynamic_daylight_time_disabled: u8,
}

const _: () = assert!(std::mem::size_of::<DynamicTimeZoneInformation>() == 432);

/// What `GetDynamicTimeZoneInformation` answers when it fails.
pub(crate) const TIME_ZONE_ID_INVALID: u32 = 0xFFFF_FFFF;

/// `TIME_ZONE_INFORMATION` (timezoneapi.h): a zone's offsets and the dates it changes on in a
/// year.
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct TimeZoneInformation {
    pub(crate) bias: i32,
    pub(crate) standard_name: [u16; 32],
    pub(crate) standard_date: SystemTime,
    pub(crate) standard_bias: i32,
    pub(crate) daylight_name: [u16; 32],
    pub(crate) daylight_date: SystemTime,
    pub(crate) daylight_bias: i32,
}

const _: () = assert!(std::mem::size_of::<TimeZoneInformation>() == 172);

/// `PROCESS_MEMORY_COUNTERS`.
#[repr(C)]
#[derive(Default)]
pub(crate) struct ProcessMemoryCounters {
    pub(crate) cb: u32,
    pub(crate) page_fault_count: u32,
    pub(crate) peak_working_set_size: usize,
    pub(crate) working_set_size: usize,
    pub(crate) quota_peak_paged_pool_usage: usize,
    pub(crate) quota_paged_pool_usage: usize,
    pub(crate) quota_peak_non_paged_pool_usage: usize,
    pub(crate) quota_non_paged_pool_usage: usize,
    pub(crate) pagefile_usage: usize,
    pub(crate) peak_pagefile_usage: usize,
}

pub(crate) const GENERIC_READ: u32 = 0x8000_0000;
pub(crate) const GENERIC_WRITE: u32 = 0x4000_0000;
pub(crate) const OPEN_EXISTING: u32 = 3;
pub(crate) const FILE_SHARE_READ: u32 = 0x1;
pub(crate) const FILE_SHARE_WRITE: u32 = 0x2;
pub(crate) const FILE_ATTRIBUTE_SYSTEM: u32 = 0x4;
pub(crate) const FILE_FLAG_OVERLAPPED: u32 = 0x4000_0000;
pub(crate) const ERROR_INVALID_FUNCTION: i32 = 1;
pub(crate) const ERROR_FILE_NOT_FOUND: i32 = 2;
pub(crate) const ERROR_ACCESS_DENIED: i32 = 5;
pub(crate) const ERROR_GEN_FAILURE: i32 = 31;
pub(crate) const ERROR_SHARING_VIOLATION: i32 = 32;
pub(crate) const ERROR_NOT_SUPPORTED: i32 = 50;
/// `LockFileEx`'s answers for a file system that takes no byte-range lock (a network share or
/// redirector that refuses it), where any other refusal is another holder's.
pub(crate) const LOCK_UNSUPPORTED: &[i32] = &[ERROR_INVALID_FUNCTION, ERROR_NOT_SUPPORTED];
pub(crate) const ERROR_IO_PENDING: u32 = 997;
/// A socket call refused for its access (winsock2.h): a bind to a port Windows has excluded.
pub(crate) const WSAEACCES: i32 = 10013;
pub(crate) const ERROR_OPERATION_ABORTED: u32 = 995;

/// `GetIfTable2`'s answer is a `MIB_IF_TABLE2`, 64-bit: the count (u32) and, at +8, that many
/// `MIB_IF_ROW2` of 1352 bytes.  In a row: the interface's GUID at +12, its alias (the friendly
/// name) and its description at +28 and +542 (wide strings of at most 257 units), and its flags
/// byte at +1152, a filter module's interface flagged by bit 1 (netioapi.h).  The flags byte
/// follows the 32-byte physical addresses, the MTU and six 4-byte enumerations from +1056
/// (1056 + 4 + 2 * 32 + 4 + 6 * 4); after it, aligned to 4, `OperStatus` (an `IF_OPER_STATUS`,
/// ifdef.h) at +1156.  Every interface is listed, those without an IP binding too -- a
/// bridge's members.
pub(crate) const IF_TABLE_ROWS: usize = 8;
pub(crate) const IF_ROW_SIZE: usize = 1352;
pub(crate) const IF_ROW_GUID: usize = 12;
pub(crate) const IF_ROW_ALIAS: usize = 28;
pub(crate) const IF_ROW_DESCRIPTION: usize = 542;
pub(crate) const IF_ROW_TEXT_UNITS: usize = 257;
pub(crate) const IF_ROW_FLAGS: usize = 1152;
pub(crate) const IF_FLAG_FILTER: u8 = 1 << 1;
pub(crate) const IF_ROW_OPER_STATUS: usize = 1156;
/// `IfOperStatusUp`: the interface passes frames -- enabled, its media connected.
pub(crate) const IF_OPER_STATUS_UP: u32 = 1;

/// TAP-Windows6's control codes (tap-windows.h: `CTL_CODE(FILE_DEVICE_UNKNOWN, n,
/// METHOD_BUFFERED, FILE_ANY_ACCESS)`): the adapter's version, and its media status
/// (connected: its link is up for the host).
pub(crate) const TAP_WIN_IOCTL_GET_VERSION: u32 = 0x0022_0008;
pub(crate) const TAP_WIN_IOCTL_SET_MEDIA_STATUS: u32 = 0x0022_0018;
/// What every TAP-Windows6 adapter's description begins with ("TAP-Windows Adapter V9", " #2" ...).
pub(crate) const TAP_DESCRIPTION: &str = "TAP-Windows Adapter V9";

pub(crate) const BCRYPT_USE_SYSTEM_PREFERRED_RNG: u32 = 0x2;

pub(crate) type CtrlHandler = unsafe extern "system" fn(u32) -> Bool;

#[link(name = "kernel32")]
extern "system" {
    pub(crate) fn LockFileEx(file: Handle, flags: u32, reserved: u32, low: u32, high: u32, overlapped: *mut Overlapped) -> Bool;
    pub(crate) fn UnlockFileEx(file: Handle, reserved: u32, low: u32, high: u32, overlapped: *mut Overlapped) -> Bool;
    pub(crate) fn GetStdHandle(which: u32) -> Handle;
    pub(crate) fn GetFileInformationByHandle(file: Handle, info: *mut ByHandleFileInformation) -> Bool;
    pub(crate) fn GetFileInformationByHandleEx(file: Handle, class: i32, info: *mut c_void, size: u32) -> Bool;
    pub(crate) fn DeviceIoControl(
        device: Handle,
        code: u32,
        input: *const c_void,
        input_size: u32,
        output: *mut c_void,
        output_size: u32,
        returned: *mut u32,
        overlapped: *mut Overlapped,
    ) -> Bool;
    pub(crate) fn GetConsoleMode(console: Handle, mode: *mut u32) -> Bool;
    pub(crate) fn SetConsoleMode(console: Handle, mode: u32) -> Bool;
    pub(crate) fn GetConsoleScreenBufferInfo(console: Handle, info: *mut ConsoleScreenBufferInfo) -> Bool;
    pub(crate) fn SetConsoleCtrlHandler(handler: Option<CtrlHandler>, add: Bool) -> Bool;
    pub(crate) fn GenerateConsoleCtrlEvent(event: u32, group: u32) -> Bool;
    pub(crate) fn OpenProcess(access: u32, inherit: Bool, pid: u32) -> Handle;
    pub(crate) fn CloseHandle(handle: Handle) -> Bool;
    pub(crate) fn GetLastError() -> u32;
    pub(crate) fn SetLastError(code: u32);
    pub(crate) fn GetCompressedFileSizeW(name: *const u16, high: *mut u32) -> u32;
    pub(crate) fn SystemTimeToTzSpecificLocalTime(zone: *const TimeZoneInformation, utc: *const SystemTime, local: *mut SystemTime) -> Bool;
    pub(crate) fn GetDynamicTimeZoneInformation(zone: *mut DynamicTimeZoneInformation) -> u32;
    pub(crate) fn GetTimeZoneInformationForYear(year: u16, dynamic: *const DynamicTimeZoneInformation, zone: *mut TimeZoneInformation) -> Bool;
    pub(crate) fn LoadLibraryW(name: *const u16) -> Handle;
    pub(crate) fn GetProcAddress(module: Handle, name: *const c_char) -> *mut c_void;
    pub(crate) fn GetCurrentProcess() -> Handle;
    pub(crate) fn K32GetProcessMemoryInfo(process: Handle, counters: *mut ProcessMemoryCounters, cb: u32) -> Bool;
    pub(crate) fn CancelIoEx(file: Handle, overlapped: *mut Overlapped) -> Bool;
    pub(crate) fn CreateFileW(name: *const u16, access: u32, share: u32, security: *mut c_void, disposition: u32, flags: u32, template: Handle) -> Handle;
    pub(crate) fn ReadFile(file: Handle, buffer: *mut c_void, length: u32, read: *mut u32, overlapped: *mut Overlapped) -> Bool;
    pub(crate) fn WriteFile(file: Handle, buffer: *const c_void, length: u32, written: *mut u32, overlapped: *mut Overlapped) -> Bool;
    pub(crate) fn GetOverlappedResult(file: Handle, overlapped: *mut Overlapped, transferred: *mut u32, wait: Bool) -> Bool;
    pub(crate) fn CreateEventW(security: *mut c_void, manual_reset: Bool, initial_state: Bool, name: *const u16) -> Handle;
    pub(crate) fn WaitForSingleObject(handle: Handle, milliseconds: u32) -> u32;
    pub(crate) fn CreateWaitableTimerExW(security: *mut c_void, name: *const u16, flags: u32, access: u32) -> Handle;
    pub(crate) fn SetWaitableTimer(timer: Handle, due: *const i64, period: i32, routine: *mut c_void, argument: *mut c_void, resume: Bool) -> Bool;
    pub(crate) fn GetNumberOfConsoleInputEvents(console: Handle, events: *mut u32) -> Bool;
    pub(crate) fn ReadConsoleInputW(console: Handle, records: *mut InputRecord, length: u32, read: *mut u32) -> Bool;
}

#[cfg(test)]
#[link(name = "iphlpapi")]
extern "system" {
    pub(crate) fn ConvertInterfaceGuidToLuid(guid: *const u8, luid: *mut u64) -> u32;
    pub(crate) fn ConvertInterfaceLuidToAlias(luid: *const u64, alias: *mut u16, length: usize) -> u32;
}

#[cfg(test)]
#[link(name = "kernel32")]
extern "system" {
    pub(crate) fn AllocConsole() -> Bool;
    pub(crate) fn WriteConsoleInputW(console: Handle, records: *const InputRecord, length: u32, written: *mut u32) -> Bool;
    pub(crate) fn SetStdHandle(which: u32, handle: Handle) -> Bool;
}

#[link(name = "iphlpapi")]
extern "system" {
    pub(crate) fn GetIfTable2(table: *mut *mut u8) -> u32;
    pub(crate) fn FreeMibTable(table: *mut c_void);
}

#[link(name = "bcrypt")]
extern "system" {
    pub(crate) fn BCryptGenRandom(algorithm: *mut c_void, buffer: *mut u8, length: u32, flags: u32) -> i32;
}
