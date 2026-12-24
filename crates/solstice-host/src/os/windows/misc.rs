//! The loader, random bytes, what the host says of itself, a thread's timers and the
//! platform, on Windows.

pub(crate) mod dylib {
    use super::super::abi::*;
    use std::os::raw::c_void;

    pub(crate) fn open(name: &str) -> Result<*mut c_void, String> {
        let wide: Vec<u16> = name.encode_utf16().chain([0]).collect();
        // SAFETY: a NUL-terminated wide name; the loader runs the library's initialisers.
        let h = unsafe { LoadLibraryW(wide.as_ptr()) };
        if h.is_null() {
            return Err(format!("{name}: {}", std::io::Error::last_os_error()));
        }
        Ok(h)
    }

    /// MinGW's way, as MSYS2 builds GTK: `lib{base}-{major}.dll` (libgtk-4-1.dll,
    /// libcairo-2.dll, libglib-2.0-0.dll).
    pub(crate) fn versioned(base: &str, major: u32) -> String {
        format!("lib{base}-{major}.dll")
    }

    pub(crate) fn symbol(handle: *mut c_void, name: &str) -> Option<*mut c_void> {
        let c = std::ffi::CString::new(name).ok()?;
        // SAFETY: a loaded module and a NUL-terminated name.
        let p = unsafe { GetProcAddress(handle, c.as_ptr()) };
        (!p.is_null()).then_some(p)
    }
}

pub(crate) mod random {
    use super::super::abi::*;

    pub(crate) fn fill(bytes: &mut [u8]) -> std::io::Result<()> {
        for chunk in bytes.chunks_mut(u32::MAX as usize) {
            // SAFETY: the chunk is live and its length passed.
            let status = unsafe { BCryptGenRandom(std::ptr::null_mut(), chunk.as_mut_ptr(), chunk.len() as u32, BCRYPT_USE_SYSTEM_PREFERRED_RNG) };
            if status != 0 {
                return Err(std::io::Error::new(std::io::ErrorKind::Other, format!("BCryptGenRandom: status {status:#x}")));
            }
        }
        Ok(())
    }

    pub(crate) const SOURCE: &str = "BCryptGenRandom";
}

pub(crate) mod sysinfo {
    use super::super::abi::*;
    use crate::sysinfo::HostFacts;

    pub(crate) fn facts() -> HostFacts {
        HostFacts { kernel: format!("Windows {}", std::env::consts::ARCH), ..HostFacts::default() }
    }

    pub(crate) fn tcp_tables() -> Option<(String, String)> {
        None
    }

    pub(crate) fn resident_bytes() -> Option<u64> {
        let mut c = ProcessMemoryCounters { cb: std::mem::size_of::<ProcessMemoryCounters>() as u32, ..Default::default() };
        // SAFETY: the process's own pseudo-handle, and live counters of the size passed.
        (unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut c, c.cb) } != 0).then_some(c.working_set_size as u64)
    }
}

pub(crate) mod sockets {
    use super::super::abi::CancelIoEx;

    /// A thread blocked in `recv` or `send` on the socket: its call is cancelled (CancelIoEx
    /// cancels the handle's pending I/O whichever thread issued it).
    pub(crate) fn wake(stream: &std::net::TcpStream) {
        use std::os::windows::io::AsRawSocket;
        // SAFETY: an open socket's handle; a null OVERLAPPED is every pending operation.
        unsafe {
            CancelIoEx(stream.as_raw_socket() as usize as *mut std::os::raw::c_void, std::ptr::null_mut());
        }
    }

    /// WSAEACCES on a bind: the port is in a range Windows has excluded -- Hyper-V, WSL and
    /// WinNAT reserve ranges of ports, and move them as they start -- or another program holds
    /// it exclusively.
    pub(crate) fn bind_refusal(error: &std::io::Error) -> Option<String> {
        (error.raw_os_error() == Some(super::super::abi::WSAEACCES)).then(|| {
            "Windows refuses the port: it is in a range Windows has reserved (Hyper-V, WSL and WinNAT reserve \
             ranges of ports, and move them; `netsh interface ipv4 show excludedportrange protocol=tcp` lists them), \
             or another program holds it exclusively -- choose a port outside the ranges"
                .to_string()
        })
    }
}

pub(crate) mod thread {
    use super::super::abi::*;
    use std::time::Duration;

    pub(crate) fn exact_timer_slack() {}

    /// Windows takes the standard library's timed park to its timer's tick, about 15.5 ms
    /// however short it is asked, where a high-resolution waitable timer keeps to about 0.5 ms.
    /// A timed park sleeps this long at most, and its caller looks again.
    pub(crate) const TIMED_WAIT_SLICE: Option<Duration> = Some(Duration::from_micros(100));

    /// The thread's high-resolution timer (Windows 10 1803 and later), closed with the thread;
    /// null where Windows has none.
    struct Timer(Handle);

    impl Drop for Timer {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: the timer is this thread's own.
                unsafe { CloseHandle(self.0) };
            }
        }
    }

    thread_local! {
        // SAFETY: no memory of ours; a null name is an unnamed timer.
        static TIMER: Timer = Timer(unsafe {
            CreateWaitableTimerExW(std::ptr::null_mut(), std::ptr::null(), CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS)
        });
    }

    /// Sleep `dur` on the thread's high-resolution timer, else the standard library's sleep,
    /// which may take it to the tick.
    pub(crate) fn sleep(dur: Duration) {
        let slept = TIMER.with(|t| {
            if t.0.is_null() {
                return false;
            }
            // relative: negative, in 100 ns units
            let due = -(((dur.as_nanos() + 99) / 100).min(i64::MAX as u128) as i64);
            // SAFETY: the thread's own timer, and `due` live through the call; no completion routine.
            unsafe { SetWaitableTimer(t.0, &due, 0, std::ptr::null_mut(), std::ptr::null_mut(), 0) != 0 && WaitForSingleObject(t.0, INFINITE) == WAIT_OBJECT_0 }
        });
        if !slept {
            std::thread::sleep(dur);
        }
    }
}

pub(crate) mod platform {
    use crate::platform::{Family, Platform, Variant};

    pub(crate) fn detect() -> Platform {
        Platform { family: Family::Windows, variant: Variant::Cpu(std::env::consts::ARCH) }
    }
}
