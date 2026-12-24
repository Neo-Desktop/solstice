//! The TAP interface's port: a reader thread takes what the host sends into a queue the port
//! takes from; the port writes what it sends.
//!
//! Reference: the Linux kernel's TUN/TAP interface documentation
//! (Documentation/networking/tuntap.rst; docs/references.md).

use super::SYS_NET;
use crate::os::abi::{EBADFD, EIO, ENETDOWN, IFF_UP};
use crate::net::{padded, EthernetPort, Waker, TAP_QUEUE_MAX};
use std::fs::File;
use std::io::{Read, Write};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError, TrySendError};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

/// A host TAP interface.  The host program opens it (`/dev/net/tun`,
/// `TUNSETIFF` with `IFF_TAP | IFF_NO_PI`), makes the descriptor non-blocking
/// and hands it over; a reader thread takes every frame the host sends into a
/// queue of at most [`TAP_QUEUE_MAX`] frames, which the port takes from when it
/// looks at the wire.
///
/// The reader does not block on the descriptor: a blocking read would hold the drop
/// until the next frame.  So when the interface is empty it parks
/// ([`std::thread::park_timeout`]) and reads again, the park growing from
/// [`READ_IDLE_MIN`] to [`READ_IDLE_MAX`] while nothing comes: a frame that follows
/// another closely is taken within tens of microseconds, and a quiet interface costs
/// one empty read a millisecond.  A frame the port SENDS unparks the reader and starts
/// the park over at the minimum, because an answer is likely: it is taken as soon as
/// the host has it, not up to a millisecond later.
///
/// Given a [`Waker`], the reader calls it after every frame it queues, and when the link
/// changes.
///
/// The link is the host interface's state ([`link_state`]): every [`LINK_POLL`] the reader
/// reads it from the interface's directory under [`SYS_NET`].  A write the interface refuses
/// as a downed one does (`EIO`, `ENETDOWN`) says the link is down at once; the next read of
/// the state says whether it still is.
///
/// Dropping the port stops the reader and waits for it, so both copies of the
/// descriptor are closed when the drop returns -- a TAP interface the machine
/// made is gone by then.
pub struct TapPort {
    name: String,
    writer: File,
    frames: Receiver<Vec<u8>>,
    overflowed: Arc<AtomicU64>,
    stop: Arc<AtomicBool>,
    /// Set when the port sends: the reader starts its park over at the minimum.
    sent: Arc<AtomicBool>,
    reader: Option<JoinHandle<()>>,
    wakes: bool,
    /// Why the reader stopped on its own (end of file, a read error), once it has.
    ended: Arc<Mutex<Option<String>>>,
    /// Why the link is down, while it is (see [`link_state`]).
    link: Arc<Mutex<Option<String>>>,
}

/// How often the reader reads the interface's link state.
pub const LINK_POLL: Duration = Duration::from_millis(100);

/// The link state of the host interface whose directory (`/sys/class/net/<name>`) is `dir`:
/// `None` when it is up, else why not.  Down when the interface is gone, administratively
/// down (`flags` without IFF_UP), without carrier (`carrier` 0), or enslaved to a bridge that
/// has disabled its port (`brport/state` 0: the bridge is down).  A TAP interface has carrier
/// while a descriptor is attached to it, so an interface that is up and attached is a link up
/// (its `operstate` reads `unknown`, and is not consulted).  A state sysfs does not give -- an
/// attribute missing or unreadable in a directory that is still there, or text that is no
/// number -- is no word on the link, and says nothing: the link is taken as up, and the adapter
/// still finds a dead link by its sends.
pub fn link_state(dir: &std::path::Path) -> Option<String> {
    let read = |f: &str| std::fs::read_to_string(dir.join(f)).ok().map(|t| t.trim().to_string());
    let flags = match read("flags") {
        Some(t) => u32::from_str_radix(t.trim_start_matches("0x"), 16).ok()?,
        None if !dir.is_dir() => return Some("the interface is gone".into()),
        None => return None,
    };
    if flags & IFF_UP as u32 == 0 {
        return Some("the interface is down".into());
    }
    if read("carrier").as_deref() == Some("0") {
        return Some("the interface has no carrier".into());
    }
    if read("brport/state").as_deref() == Some("0") {
        return Some("its bridge port is disabled (the bridge is down)".into());
    }
    None
}

/// Why a read error ends the reader, in words.  EBADFD is the interface deleted under its
/// descriptor (`ip link delete`): no later read recovers it.
fn reader_end(e: &std::io::Error) -> String {
    if e.raw_os_error() == Some(EBADFD) {
        format!("the interface was deleted (read error: {e}; a restart of the machine attaches one made again)")
    } else {
        format!("read error: {e}")
    }
}

/// Whether a write error is a downed interface's: the link is down, not the descriptor bad.
fn is_link_error(e: &std::io::Error) -> bool {
    // EIO: a TAP interface that is not up refuses what is written to it; ENETDOWN.
    matches!(e.raw_os_error(), Some(EIO) | Some(ENETDOWN))
}

/// The reader's shortest park when the interface has no frame: right after a frame
/// came in or went out.
pub const READ_IDLE_MIN: Duration = Duration::from_micros(50);
/// Its longest, which it doubles up to while nothing comes: the most a frame waits in
/// the host before it is queued, on a quiet interface.
pub const READ_IDLE_MAX: Duration = Duration::from_millis(1);

impl TapPort {
    /// Take ownership of `file`, a non-blocking TAP descriptor with no
    /// packet-information header.  (A blocking descriptor would hold the reader,
    /// and so the drop, until the next frame.)
    #[cfg(test)]
    pub fn new(name: &str, file: File) -> std::io::Result<TapPort> {
        TapPort::with_capacity(name, file, TAP_QUEUE_MAX)
    }

    /// The same, holding at most `capacity` frames.
    #[cfg(test)]
    pub fn with_capacity(name: &str, file: File, capacity: usize) -> std::io::Result<TapPort> {
        TapPort::spawn(name, file, capacity, None, TapPort::interface_dir(name))
    }

    /// The same as [`TapPort::new`], calling `waker` after every frame it queues and when the
    /// link changes.
    pub fn with_waker(name: &str, file: File, waker: Waker) -> std::io::Result<TapPort> {
        TapPort::spawn(name, file, TAP_QUEUE_MAX, Some(waker), TapPort::interface_dir(name))
    }

    /// The same, reading the link state from `dir` in place of the interface's own directory
    /// (tests: a directory of `flags`/`carrier` files stands in for it).
    #[cfg(test)]
    pub fn with_link_dir(
        name: &str,
        file: File,
        waker: Option<Waker>,
        dir: std::path::PathBuf,
    ) -> std::io::Result<TapPort> {
        TapPort::spawn(name, file, TAP_QUEUE_MAX, waker, Some(dir))
    }

    /// The interface's directory under [`SYS_NET`], if it has one: a descriptor that is no
    /// named interface's has no link state to read, and its link is up.
    fn interface_dir(name: &str) -> Option<std::path::PathBuf> {
        let d = std::path::Path::new(SYS_NET).join(name);
        (!name.is_empty() && d.is_dir()).then_some(d)
    }

    fn spawn(
        name: &str,
        file: File,
        capacity: usize,
        waker: Option<Waker>,
        link_dir: Option<std::path::PathBuf>,
    ) -> std::io::Result<TapPort> {
        let wakes = waker.is_some();
        let mut reader = file.try_clone()?;
        let (tx, rx) = mpsc::sync_channel(capacity);
        let overflowed = Arc::new(AtomicU64::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let sent = Arc::new(AtomicBool::new(false));
        let ended = Arc::new(Mutex::new(None));
        let link = Arc::new(Mutex::new(link_dir.as_deref().and_then(link_state)));
        let (lost, stopped, kicked, end) = (overflowed.clone(), stop.clone(), sent.clone(), ended.clone());
        let link_seen = link.clone();
        // The reader's own end, recorded for the port to say (a drop's stop is not one).
        let record_end = move |why: String| {
            if let Ok(mut e) = end.lock() {
                *e = Some(why);
            }
        };
        let handle = std::thread::Builder::new()
            .name(format!("tap {name}"))
            .spawn(move || {
                let mut buf = vec![0u8; 65536];
                let mut idle = READ_IDLE_MIN;
                let mut link_read = std::time::Instant::now();
                while !stopped.load(Ordering::Acquire) {
                    if kicked.swap(false, Ordering::AcqRel) {
                        idle = READ_IDLE_MIN;
                    }
                    // The link state, every LINK_POLL: a change wakes the machine, so the port
                    // reports it at once.
                    if let Some(dir) = link_dir.as_deref().filter(|_| link_read.elapsed() >= LINK_POLL) {
                        link_read = std::time::Instant::now();
                        let now = link_state(dir);
                        let changed = link_seen.lock().is_ok_and(|mut l| std::mem::replace(&mut *l, now.clone()) != now);
                        if changed {
                            if let Some(w) = &waker {
                                w();
                            }
                        }
                    }
                    match reader.read(&mut buf) {
                        Ok(0) => {
                            record_end("end of file".into());
                            break;
                        }
                        Ok(n) => {
                            idle = READ_IDLE_MIN;
                            match tx.try_send(buf[..n].to_vec()) {
                                Ok(()) => {
                                    if let Some(w) = &waker {
                                        w();
                                    }
                                }
                                Err(TrySendError::Full(_)) => {
                                    lost.fetch_add(1, Ordering::Relaxed);
                                }
                                Err(TrySendError::Disconnected(_)) => break,
                            }
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            std::thread::park_timeout(idle);
                            idle = (idle * 2).min(READ_IDLE_MAX);
                        }
                        Err(e) => {
                            record_end(reader_end(&e));
                            break;
                        }
                    }
                }
            })?;
        Ok(TapPort {
            name: name.into(),
            writer: file,
            frames: rx,
            overflowed,
            stop,
            sent,
            reader: Some(handle),
            wakes,
            ended,
            link,
        })
    }
}

impl Drop for TapPort {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(h) = self.reader.take() {
            h.thread().unpark();
            let _ = h.join();
        }
    }
}

impl EthernetPort for TapPort {
    fn send(&mut self, frame: &[u8]) -> Result<(), String> {
        let f = padded(frame)?;
        if let Err(e) = self.writer.write_all(&f) {
            if is_link_error(&e) {
                // The link is down now; the reader's next read of the state says until when.
                if let Ok(mut l) = self.link.lock() {
                    l.get_or_insert_with(|| format!("a write failed: {e}"));
                }
            }
            return Err(format!("tap {}: {e}", self.name));
        }
        // An answer is likely: the reader looks at once, and soon again.
        self.sent.store(true, Ordering::Release);
        if let Some(h) = &self.reader {
            h.thread().unpark();
        }
        Ok(())
    }

    fn recv(&mut self) -> Option<Vec<u8>> {
        match self.frames.try_recv() {
            Ok(f) => Some(f),
            Err(TryRecvError::Empty) | Err(TryRecvError::Disconnected) => None,
        }
    }

    fn overflowed(&self) -> u64 {
        self.overflowed.load(Ordering::Relaxed)
    }

    fn describe(&self) -> String {
        format!("tap {}", self.name)
    }

    fn wakes(&self) -> bool {
        self.wakes
    }

    fn ended(&self) -> Option<String> {
        self.ended.lock().ok().and_then(|e| e.clone())
    }

    fn link_down(&self) -> Option<String> {
        self.link.lock().ok().and_then(|l| l.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::net::MIN_FRAME;

    /// A wire that says nothing of its own: what a wire is when it does not say.
    struct Quiet;

    impl EthernetPort for Quiet {
        fn send(&mut self, _frame: &[u8]) -> Result<(), String> {
            Ok(())
        }
        fn recv(&mut self) -> Option<Vec<u8>> {
            None
        }
        fn describe(&self) -> String {
            "quiet".into()
        }
    }

    #[test]
    fn a_tap_descriptor_carries_frames_both_ways_and_closes_on_drop() {
        // A socketpair of datagrams stands in for the TAP descriptor: one read,
        // one frame, as a TAP interface gives them; non-blocking, as handed over.
        use std::os::unix::net::UnixDatagram;
        let (ours, host) = UnixDatagram::pair().unwrap();
        ours.set_nonblocking(true).unwrap();
        let file = File::from(std::os::fd::OwnedFd::from(ours));
        let mut tap = TapPort::new("test0", file).unwrap();
        host.send(&[0x11; 64]).unwrap();
        assert_eq!(wait_for_frame(&mut tap), Some(vec![0x11; 64]));
        assert_eq!(tap.recv(), None);
        tap.send(&[0x22; 20]).unwrap();
        let mut buf = [0u8; 100];
        host.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        assert_eq!(host.recv(&mut buf).unwrap(), MIN_FRAME);
        assert_eq!(tap.ended(), None, "the reader runs on");
        // Dropping the port stops its reader: both copies of the descriptor are
        // closed when the drop returns, so the host end has no peer.
        drop(tap);
        assert!(host.send(&[0; 60]).is_err());
    }

    #[test]
    fn an_answer_to_what_the_port_sent_is_taken_without_the_readers_longest_park() {
        // The reader has been idle long enough to park its longest; the port sends (which
        // unparks it), the host answers at once, and the answer is queued.  The timing is not
        // asserted -- a loaded host makes it loose -- only that the wake and the drop work.
        use std::os::unix::net::UnixDatagram;
        let (ours, host) = UnixDatagram::pair().unwrap();
        ours.set_nonblocking(true).unwrap();
        let file = File::from(std::os::fd::OwnedFd::from(ours));
        let mut tap = TapPort::new("test2", file).unwrap();
        std::thread::sleep(Duration::from_millis(20));
        tap.send(&[0x33; 60]).unwrap();
        let mut buf = [0u8; 100];
        host.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        assert_eq!(host.recv(&mut buf).unwrap(), 60);
        host.send(&[0x44; 60]).unwrap();
        assert_eq!(wait_for_frame(&mut tap), Some(vec![0x44; 60]));
        // Dropping it unparks and stops the reader at once.
        let t0 = std::time::Instant::now();
        drop(tap);
        assert!(t0.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn a_waker_is_called_for_each_frame_queued() {
        use std::os::unix::net::UnixDatagram;
        use std::sync::atomic::AtomicUsize;
        let (ours, host) = UnixDatagram::pair().unwrap();
        ours.set_nonblocking(true).unwrap();
        let file = File::from(std::os::fd::OwnedFd::from(ours));
        let calls = Arc::new(AtomicUsize::new(0));
        let c = calls.clone();
        let mut tap = TapPort::with_waker("test3", file, Arc::new(move || {
            c.fetch_add(1, Ordering::SeqCst);
        }))
        .unwrap();
        assert!(tap.wakes());
        host.send(&[0x55; 60]).unwrap();
        assert_eq!(wait_for_frame(&mut tap), Some(vec![0x55; 60]));
        // Called just after the frame is queued: the port may see the frame first.
        let t0 = std::time::Instant::now();
        while calls.load(Ordering::SeqCst) == 0 && t0.elapsed().as_secs() < 5 {
            std::thread::yield_now();
        }
        assert_eq!(calls.load(Ordering::SeqCst), 1, "called once for the frame");
        assert!(!Quiet.wakes());
    }

    #[test]
    fn the_link_state_is_read_from_the_interfaces_flags_carrier_and_bridge_port() {
        let dir = std::env::temp_dir().join(format!("solstice-link-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("brport")).unwrap();
        let put = |f: &str, v: &str| std::fs::write(dir.join(f), v).unwrap();
        put("flags", "0x1303\n");
        put("carrier", "1\n");
        put("brport/state", "3\n");
        assert_eq!(link_state(&dir), None, "up, carrier, forwarding");
        put("brport/state", "0\n");
        assert!(link_state(&dir).unwrap().contains("bridge port"));
        put("brport/state", "3\n");
        put("carrier", "0\n");
        assert!(link_state(&dir).unwrap().contains("carrier"));
        put("flags", "0x1002\n");
        assert!(link_state(&dir).unwrap().contains("is down"));
        assert!(link_state(&dir.join("nothing")).unwrap().contains("gone"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_link_state_sysfs_does_not_give_is_no_word_on_the_link() {
        // An unusual system: the interface's directory is there, its `flags` missing or not a
        // number.  The link is not called down (nor gone) for it.
        let dir = std::env::temp_dir().join(format!("solstice-link-odd-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(link_state(&dir), None, "no flags in a directory that is there");
        std::fs::write(dir.join("flags"), "up\n").unwrap();
        assert_eq!(link_state(&dir), None, "flags that are no number");
        std::fs::write(dir.join("flags"), "0x1003\n").unwrap();
        std::fs::write(dir.join("carrier"), "?\n").unwrap();
        assert_eq!(link_state(&dir), None, "a carrier that is neither 0 nor 1");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_tap_deleted_under_the_reader_is_said_in_words() {
        let gone = std::io::Error::from_raw_os_error(EBADFD);
        assert!(reader_end(&gone).starts_with("the interface was deleted"), "{}", reader_end(&gone));
        let other = std::io::Error::from_raw_os_error(EIO);
        assert!(reader_end(&other).starts_with("read error: "));
    }

    #[test]
    fn a_tap_ports_link_follows_the_interface_and_a_change_wakes_the_machine() {
        use std::os::unix::net::UnixDatagram;
        use std::sync::atomic::AtomicUsize;
        let dir = std::env::temp_dir().join(format!("solstice-link-tap-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("flags"), "0x1003").unwrap();
        std::fs::write(dir.join("carrier"), "1").unwrap();
        let (ours, _host) = UnixDatagram::pair().unwrap();
        ours.set_nonblocking(true).unwrap();
        let file = File::from(std::os::fd::OwnedFd::from(ours));
        let calls = Arc::new(AtomicUsize::new(0));
        let c = calls.clone();
        let waker: Waker = Arc::new(move || {
            c.fetch_add(1, Ordering::SeqCst);
        });
        let tap = TapPort::with_link_dir("test5", file, Some(waker), dir.clone()).unwrap();
        assert_eq!(tap.link_down(), None);
        // The reader publishes the new state and then calls the waker, so the test waits for the
        // wake, not for the state (which is visible a moment before the call): once woken, the
        // machine must read the change.
        let woken = |n: usize| {
            let t0 = std::time::Instant::now();
            while calls.load(Ordering::SeqCst) < n && t0.elapsed().as_secs() < 5 {
                std::thread::yield_now();
            }
            calls.load(Ordering::SeqCst) >= n
        };
        std::fs::write(dir.join("flags"), "0x1002").unwrap();
        assert!(woken(1), "the change woke the machine");
        assert_eq!(tap.link_down().as_deref(), Some("the interface is down"), "and the woken machine reads it");
        std::fs::write(dir.join("flags"), "0x1003").unwrap();
        assert!(woken(2), "the change back woke it again");
        assert_eq!(tap.link_down(), None, "and it comes back");
        drop(tap);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The next frame the reader queued, waiting up to five seconds for it.
    fn wait_for_frame(tap: &mut TapPort) -> Option<Vec<u8>> {
        let t0 = std::time::Instant::now();
        while t0.elapsed().as_secs() < 5 {
            if let Some(f) = tap.recv() {
                return Some(f);
            }
            std::thread::yield_now();
        }
        None
    }

    #[test]
    fn the_readers_end_is_recorded_with_its_reason() {
        // A stream socketpair: its peer closing is an end of file to the reader.  (A TAP
        // interface deleted under a real one is a read error, EBADFD: `reader_end`.)
        use std::os::unix::net::UnixStream;
        let (ours, host) = UnixStream::pair().unwrap();
        ours.set_nonblocking(true).unwrap();
        let file = File::from(std::os::fd::OwnedFd::from(ours));
        let tap = TapPort::new("test4", file).unwrap();
        assert_eq!(tap.ended(), None);
        drop(host);
        let t0 = std::time::Instant::now();
        while tap.ended().is_none() && t0.elapsed().as_secs() < 5 {
            std::thread::yield_now();
        }
        assert_eq!(tap.ended().as_deref(), Some("end of file"));
        assert!(Quiet.ended().is_none());
    }

    #[test]
    fn a_full_tap_queue_drops_and_counts_what_the_host_sends_next() {
        use std::os::unix::net::UnixDatagram;
        let (ours, host) = UnixDatagram::pair().unwrap();
        ours.set_nonblocking(true).unwrap();
        let file = File::from(std::os::fd::OwnedFd::from(ours));
        let mut tap = TapPort::with_capacity("test1", file, 2).unwrap();
        for i in 0..5u8 {
            host.send(&[i; 60]).unwrap();
        }
        // The reader has taken all five once three are lost past the two queued.
        let t0 = std::time::Instant::now();
        while tap.overflowed() < 3 && t0.elapsed().as_secs() < 5 {
            std::thread::yield_now();
        }
        assert_eq!(tap.overflowed(), 3);
        assert_eq!(tap.recv(), Some(vec![0; 60]), "the oldest frames are kept");
        assert_eq!(tap.recv(), Some(vec![1; 60]));
        assert_eq!(tap.recv(), None);
    }
}
