//! macOS: the POSIX calls (`os/unix`) with Darwin's numbers, and Apple's vmnet as the wire.
//! No TUN/TAP.

pub(crate) mod abi;
pub(crate) mod vmnet;

pub(crate) mod imp {
    pub(crate) use super::super::unix::{sockets, fs, process, random, sysinfo, term, time, user};
    pub(crate) use super::super::unix::thread;
    pub(crate) use super::super::no_hugepages as memory;
    pub(crate) mod tools {
        use crate::tool::Tool;
        /// macOS ships all but bubblewrap in /usr/bin.
        pub(crate) const EXPECTED: &[Tool] = &[Tool::Gzip, Tool::Bzip2, Tool::Curl, Tool::Tar];
        pub(crate) fn remedy(tool: Tool) -> String {
            match tool {
                Tool::Bwrap => "bubblewrap is Linux's; macOS has none".to_string(),
                Tool::QemuImg | Tool::QemuIo => "install QEMU (brew install qemu) and put it on the search path".to_string(),
                // macOS ships gzip, bzip2, curl and tar: a search path that lost them
                _ => format!("macOS ships {} in /usr/bin: put /usr/bin on the search path", tool.program()),
            }
        }
    }
    pub(crate) mod dylib {
        pub(crate) use super::super::super::unix::dylib::symbol;
        use std::os::raw::c_void;

        /// Where Homebrew keeps its libraries: Apple Silicon's prefix, then Intel's.  The loader
        /// searches neither for a library asked for by its name alone.
        const HOMEBREW: [&str; 2] = ["/opt/homebrew/lib", "/usr/local/lib"];

        /// The library by its name, as the loader finds it; failing that, in Homebrew's
        /// directories.  The loader's own answer is the one given when none has it.
        pub(crate) fn open(name: &str) -> Result<*mut c_void, String> {
            let first = super::super::super::unix::dylib::open(name);
            if first.is_ok() || name.contains('/') {
                return first;
            }
            HOMEBREW.iter().find_map(|dir| super::super::super::unix::dylib::open(&format!("{dir}/{name}")).ok()).map_or(first, Ok)
        }

        /// Mach-O's way: `lib{base}.{major}.dylib`, a library's install name (Homebrew's
        /// libgtk-4.1.dylib, libcairo.2.dylib, libglib-2.0.0.dylib).
        pub(crate) fn versioned(base: &str, major: u32) -> String {
            format!("lib{base}.{major}.dylib")
        }
    }
    pub(crate) mod display {
        // The window server of the login session, which names itself in no variable: a process
        // started in that session reaches it, one started over SSH does not.
        pub(crate) const VARIABLES: &[&str] = &[];
        /// What sshd sets in a login's environment: a process with any of them was started over
        /// SSH, outside the session that has the window server.
        const SSH: [&str; 3] = ["SSH_CONNECTION", "SSH_CLIENT", "SSH_TTY"];
        /// A Mac's menus are in the bar at the top of the screen.
        pub(crate) const DESKTOP_MENU_BAR: bool = true;

        pub(crate) fn windowed() -> Result<(), String> {
            Ok(())
        }

        /// A display is reachable from a process of the Mac's own login session; one started
        /// over SSH has no window server to open a window on, and GTK would fail to start.
        pub(crate) fn reachable_from(get: &dyn Fn(&str) -> Option<String>) -> Result<(), String> {
            if SSH.iter().any(|k| get(k).is_some_and(|v| !v.is_empty())) {
                Err("no display reachable (started over SSH: a window opens only from a terminal on the Mac itself)".to_string())
            } else {
                Ok(())
            }
        }

        /// The application's icon, the Dock's and the application switcher's, from a PNG's bytes:
        /// `[NSApp setApplicationIconImage: [[NSImage alloc] initWithData: ...]]`.  A program
        /// that is not an application bundle has no other way to an icon.  Called on the main
        /// thread, once the toolkit has made the application (AppKit is loaded by then).
        pub(crate) fn set_application_icon(png: &[u8]) -> Result<(), String> {
            use std::os::raw::{c_char, c_void};
            type Id = *mut c_void;
            let objc = super::dylib::open("/usr/lib/libobjc.A.dylib")?;
            let function = |name: &str| super::dylib::symbol(objc, name).ok_or_else(|| format!("libobjc has no {name}"));
            let (get_class, register, send) = (function("objc_getClass")?, function("sel_registerName")?, function("objc_msgSend")?);
            // SAFETY: the three are the Objective-C runtime's functions, with these C signatures;
            // objc_msgSend is called through the signature of each method it sends, as the
            // runtime requires.  Every name is NUL-terminated, every receiver checked for nil
            // before it is sent to, and the bytes outlive the call that copies them.
            unsafe {
                let get_class: unsafe extern "C" fn(*const c_char) -> Id = std::mem::transmute(get_class);
                let register: unsafe extern "C" fn(*const c_char) -> Id = std::mem::transmute(register);
                let send0: unsafe extern "C" fn(Id, Id) -> Id = std::mem::transmute(send);
                let send1: unsafe extern "C" fn(Id, Id, Id) -> Id = std::mem::transmute(send);
                let send_bytes: unsafe extern "C" fn(Id, Id, *const c_void, usize) -> Id = std::mem::transmute(send);
                let class = |name: &'static [u8]| {
                    let c = get_class(name.as_ptr().cast());
                    if c.is_null() {
                        Err(format!("no class {}", String::from_utf8_lossy(&name[..name.len() - 1])))
                    } else {
                        Ok(c)
                    }
                };
                let sel = |name: &'static [u8]| register(name.as_ptr().cast());
                let app = send0(class(b"NSApplication\0")?, sel(b"sharedApplication\0"));
                let data = send_bytes(class(b"NSData\0")?, sel(b"dataWithBytes:length:\0"), png.as_ptr().cast(), png.len());
                if app.is_null() || data.is_null() {
                    return Err("no application, or no data object".to_string());
                }
                let image = send1(send0(class(b"NSImage\0")?, sel(b"alloc\0")), sel(b"initWithData:\0"), data);
                if image.is_null() {
                    return Err("the picture is not one AppKit reads".to_string());
                }
                send1(app, sel(b"setApplicationIconImage:\0"), image);
            }
            Ok(())
        }

        #[cfg(test)]
        mod tests {
            #[test]
            fn an_ssh_login_reaches_no_window_server() {
                assert_eq!(super::reachable_from(&|_| None), Ok(()));
                let ssh = |k: &str| (k == "SSH_CONNECTION").then(|| "192.0.2.1 50000 192.0.2.2 22".to_string());
                assert!(super::reachable_from(&ssh).is_err());
                let empty = |k: &str| (k == "SSH_TTY").then(String::new);
                assert_eq!(super::reachable_from(&empty), Ok(()), "an empty variable names nothing");
            }
        }
    }
    pub(crate) mod platform {
        pub(crate) fn detect() -> crate::platform::Platform {
            super::super::super::unix::platform::detect_as(crate::platform::Family::MacOs)
        }
    }
    pub(crate) mod net {
        use crate::net::Wire;
        pub(crate) use super::super::super::no_tap as tap;
        pub(crate) use super::super::super::unix::net::{no_network, REFUSAL};
        pub(crate) use super::super::vmnet;

        pub(crate) const WIRES: &[Wire] = &[Wire::Vmnet];

        /// The loopback interface carries 127.0.0.1 alone: no other 127/8 address is the
        /// host's to bind.
        pub(crate) const LOOPBACK_NET: bool = false;
    }

    #[cfg(test)]
    mod tests {
        use crate::tool::Tool;

        #[test]
        fn macos_has_no_bubblewrap_and_ships_the_rest_in_usr_bin() {
            assert_eq!(super::tools::remedy(Tool::Bwrap), "bubblewrap is Linux's; macOS has none");
            for tool in [Tool::Gzip, Tool::Bzip2, Tool::Curl, Tool::Tar] {
                assert_eq!(
                    super::tools::remedy(tool),
                    format!("macOS ships {} in /usr/bin: put /usr/bin on the search path", tool.program())
                );
            }
        }
    }
}
