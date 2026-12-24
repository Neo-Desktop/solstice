//! The client side: what a frontend thread holds.  A [`DebugHandle`] reaches the controller
//! from any thread; [`DebugHandle::attach`] makes the one controlling client, a
//! [`DebugClient`], which sends commands and waits for their answers, raises the interrupt, and
//! waits for the machine to pause.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use super::{Command, DebugError, DebugState, Reply, StopRecord};

/// A command on its way to the emulation thread, and where its answer goes.
pub(crate) struct Envelope {
    pub cmd: Command,
    pub client: u64,
    pub reply: Sender<Result<Reply, DebugError>>,
}

/// What the emulation thread publishes for the clients: the state, the last pause's record
/// and how many pauses there have been.
#[derive(Clone, Debug)]
pub(crate) struct Board {
    pub epoch: u64,
    pub state: DebugState,
    pub stop: Option<StopRecord>,
    /// The controller is gone (the run ended).
    pub gone: bool,
}

/// The cells the controller and its clients share.
pub(crate) struct SharedDebug {
    /// The interrupt: read at the service tick and between laps (the lap then ends at the next
    /// instruction boundary).
    pub interrupt: Arc<AtomicBool>,
    pub board: Mutex<Board>,
    pub changed: Condvar,
    /// The controlling client: its number and name.
    pub control: Mutex<Option<(u64, String)>>,
    pub next_client: AtomicU64,
    /// The native API's token (set when power is applied with `[debug] api_listen`).
    pub token: Mutex<Option<String>>,
    /// What a client may do.
    pub access: Mutex<super::DebugAccess>,
    /// The machine's cells: a pause asked ends the run loop's nap between laps (power applied).
    pub waker: Mutex<Option<solstice_machine_ppcas::machine::Shared>>,
}

pub(crate) fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl SharedDebug {
    pub fn new() -> Arc<SharedDebug> {
        Arc::new(SharedDebug {
            interrupt: Arc::new(AtomicBool::new(false)),
            board: Mutex::new(Board { epoch: 0, state: DebugState::Running, stop: None, gone: false }),
            changed: Condvar::new(),
            control: Mutex::new(None),
            next_client: AtomicU64::new(1),
            token: Mutex::new(None),
            access: Mutex::new(super::DebugAccess::Checkpoint),
            waker: Mutex::new(None),
        })
    }

    /// A pause is asked: the run loop's nap between laps ends, so it is taken at once.  Only a
    /// pause wakes it: the pause is taken before the next instruction, so the guest cannot see
    /// the nap end early.
    pub fn wake(&self) {
        if let Some(w) = lock(&self.waker).as_ref() {
            w.wake_nap();
        }
    }

    /// The pause asked is taken.
    pub fn woken(&self) {
        if let Some(w) = lock(&self.waker).as_ref() {
            w.clear_wake();
        }
    }

    /// The emulation thread changes the board: the clients waiting are woken.
    pub fn post(&self, f: impl FnOnce(&mut Board)) {
        let mut b = lock(&self.board);
        f(&mut b);
        self.changed.notify_all();
    }
}

/// A frontend's way to the controller, from any thread.  Cheap to clone.
#[derive(Clone)]
pub struct DebugHandle {
    pub(crate) tx: Sender<Envelope>,
    pub(crate) shared: Arc<SharedDebug>,
}

impl DebugHandle {
    /// Become the controlling client, named `client` (in the trace and in `status`); `pause`
    /// pauses the machine as it attaches.  Refused (`busy`) while another client controls it.
    /// The client lets go when it is dropped ([`DebugClient::detach`]).
    pub fn attach(&self, client: &str, pause: bool) -> Result<DebugClient, DebugError> {
        let (c, rx) = self.attach_posted(client, pause)?;
        match rx.recv().unwrap_or_else(|_| Err(DebugError::new("gone", "the run ended before it answered"))) {
            Ok(_) => Ok(c),
            Err(e) => {
                c.refused();
                Err(e)
            }
        }
    }

    /// [`DebugHandle::attach`], its answer not waited for: the client, and where the answer
    /// arrives (an attach that pauses is answered at the pause, which may be an IPL away).  An
    /// answer that is an error is let go with [`DebugClient::refused`].
    pub fn attach_posted(&self, client: &str, pause: bool) -> Result<(DebugClient, Receiver<Result<Reply, DebugError>>), DebugError> {
        let id = self.shared.next_client.fetch_add(1, Ordering::Relaxed);
        {
            let mut control = lock(&self.shared.control);
            if let Some((_, name)) = control.as_ref() {
                return Err(DebugError::new("busy", format!("{name} controls the machine; one client at a time")));
            }
            *control = Some((id, client.to_string()));
        }
        let mut c = DebugClient { handle: self.clone(), id, detached: false };
        match c.post(Command::Attach { client: client.to_string(), pause }) {
            Ok(rx) => Ok((c, rx)),
            Err(e) => {
                c.detached = true;
                c.release();
                Err(e)
            }
        }
    }

    /// Raise the interrupt, from any thread (an observer's pause): the machine pauses at an
    /// instruction boundary, a nap between laps ended for it.
    pub fn interrupt(&self) {
        self.shared.interrupt.store(true, Ordering::Relaxed);
        self.shared.wake();
    }

    /// The state as the emulation thread last published it.
    pub fn state(&self) -> DebugState {
        lock(&self.shared.board).state.clone()
    }

    /// How many pauses there have been: the number a [`DebugHandle::wait_stop`] waits past.
    pub fn epoch(&self) -> u64 {
        lock(&self.shared.board).epoch
    }

    /// The last pause's record.
    pub fn last_stop(&self) -> Option<StopRecord> {
        lock(&self.shared.board).stop.clone()
    }

    /// Wait until the machine has paused after pause number `after` and stands paused, for at
    /// most `timeout`: the pause's number and record.  `None` on the timeout, or when the run
    /// ended.
    pub fn wait_stop(&self, after: u64, timeout: Duration) -> Option<(u64, StopRecord)> {
        let end = Instant::now() + timeout;
        let mut b = lock(&self.shared.board);
        loop {
            if b.epoch > after && matches!(b.state, DebugState::Paused(_)) {
                return b.stop.clone().map(|s| (b.epoch, s));
            }
            if b.gone {
                return None;
            }
            let now = Instant::now();
            if now >= end {
                return None;
            }
            b = self.shared.changed.wait_timeout(b, end - now).unwrap_or_else(|e| e.into_inner()).0;
        }
    }

    /// Whether `given` is the run's native API token (none set: nothing is).
    pub fn token_matches(&self, given: &str) -> bool {
        lock(&self.shared.token).as_deref().is_some_and(|t| super::discovery::token_matches(t, given))
    }

    /// What a client may do (`[debug] access`).
    pub fn access(&self) -> super::DebugAccess {
        *lock(&self.shared.access)
    }

    /// The controlling client's name.
    pub fn controller(&self) -> Option<String> {
        lock(&self.shared.control).as_ref().map(|(_, n)| n.clone())
    }

    /// Whether the run has ended (no command will be answered).
    pub fn gone(&self) -> bool {
        lock(&self.shared.board).gone
    }
}

/// The controlling client.  Dropping it detaches.
pub struct DebugClient {
    handle: DebugHandle,
    id: u64,
    detached: bool,
}

impl DebugClient {
    /// Send `cmd` and wait for its answer (a `Step` or a `Continue` is answered when the
    /// machine has stepped, or runs).  `gone` when the run ended first.
    pub fn send(&self, cmd: Command) -> Result<Reply, DebugError> {
        let rx = self.post(cmd)?;
        rx.recv().unwrap_or_else(|_| Err(DebugError::new("gone", "the run ended before it answered")))
    }

    /// As [`DebugClient::send`], waiting at most `timeout`; `Err(timeout)` leaves the command
    /// queued (its answer is dropped).
    pub fn send_timeout(&self, cmd: Command, timeout: Duration) -> Result<Reply, DebugError> {
        let rx = self.post(cmd)?;
        match rx.recv_timeout(timeout) {
            Ok(answer) => answer,
            Err(mpsc::RecvTimeoutError::Timeout) => Err(DebugError::new("timeout", "no answer in time; the machine may be between IPLs")),
            Err(mpsc::RecvTimeoutError::Disconnected) => Err(DebugError::new("gone", "the run ended before it answered")),
        }
    }

    /// Queue `cmd`; its answer arrives on the receiver.
    pub fn post(&self, cmd: Command) -> Result<Receiver<Result<Reply, DebugError>>, DebugError> {
        if self.detached {
            return Err(DebugError::new("not-attached", "the client has detached"));
        }
        let (reply, rx) = mpsc::channel();
        // the nap's wake raised before the command is queued: whoever takes the command (the
        // standby that cannot pause, the run loop that does) finds it raised and clears it
        if matches!(cmd, Command::Interrupt | Command::Attach { pause: true, .. }) {
            self.handle.shared.wake();
        }
        self.handle.tx.send(Envelope { cmd, client: self.id, reply }).map_err(|_| DebugError::new("gone", "the run has ended"))?;
        Ok(rx)
    }

    /// Pause the machine at an instruction boundary, within a service tick (GDB's Ctrl-C).
    /// Returns at once; the pause is seen with [`DebugHandle::wait_stop`].
    pub fn interrupt(&self) {
        self.handle.shared.interrupt.store(true, Ordering::Relaxed);
        self.handle.shared.wake();
    }

    /// The handle the client was made from.
    pub fn handle(&self) -> &DebugHandle {
        &self.handle
    }

    /// Let go: the client's breakpoints are removed, a paused machine runs on, and another
    /// client may attach.
    pub fn detach(mut self) -> Result<Reply, DebugError> {
        let r = self.send(Command::Detach);
        self.detached = true;
        self.release();
        r
    }

    /// The attach was refused: the client lets go of the control it took, with no detach sent.
    pub fn refused(mut self) {
        self.detached = true;
        self.release();
    }

    fn release(&mut self) {
        let mut control = lock(&self.handle.shared.control);
        if control.as_ref().is_some_and(|(id, _)| *id == self.id) {
            *control = None;
        }
    }
}

impl Drop for DebugClient {
    fn drop(&mut self) {
        if !self.detached {
            // the detach is queued, not waited for: a client dropped on a thread that ends
            let _ = self.post(Command::Detach);
            self.detached = true;
            self.release();
        }
    }
}
