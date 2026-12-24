//! What one Meridian's threads share: where its log goes, and whether it has been told to stop.
//!
//! A Meridian is the `meridian` program, its log its standard output, or one inside a machine's
//! own run ([`crate::start`]), its log the run's file.  Each thread a Meridian starts
//! ([`spawn`]) carries its context, so what any part of it says ([`say`]) goes to its log and
//! its loops end once it is stopped ([`stopped`]).  A thread with no context says to standard
//! output and is never stopped.

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Where a Meridian's lines go: each line whole, without its end.
pub type Log = Arc<dyn Fn(&str) + Send + Sync>;

#[derive(Clone)]
pub struct Context {
    pub log: Log,
    pub stop: Arc<AtomicBool>,
}

impl Context {
    /// A context whose log is standard output, never stopped from outside.
    pub fn stdout() -> Context {
        Context {
            log: Arc::new(|line: &str| println!("{line}")),
            stop: Arc::new(AtomicBool::new(false)),
        }
    }
}

thread_local! {
    static CURRENT: RefCell<Option<Context>> = const { RefCell::new(None) };
}

/// This thread's context from now on.
pub fn enter(ctx: Context) {
    CURRENT.with(|c| *c.borrow_mut() = Some(ctx));
}

/// This thread's context from now on: `ctx`, or none.
pub fn set(ctx: Option<Context>) {
    CURRENT.with(|c| *c.borrow_mut() = ctx);
}

/// This thread's context, if it has one.
pub fn current() -> Option<Context> {
    CURRENT.with(|c| c.borrow().clone())
}

/// A line for this thread's Meridian's log.
pub fn say(line: &str) {
    CURRENT.with(|c| match &*c.borrow() {
        Some(ctx) => (ctx.log)(line),
        None => println!("{line}"),
    })
}

/// Whether this thread's Meridian has been told to stop.
pub fn stopped() -> bool {
    CURRENT.with(|c| {
        c.borrow()
            .as_ref()
            .is_some_and(|ctx| ctx.stop.load(Ordering::Relaxed))
    })
}

/// A sleep that ends early once this thread's Meridian is told to stop.
pub fn sleep(d: Duration) {
    let until = Instant::now() + d;
    loop {
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() || stopped() {
            return;
        }
        std::thread::sleep(left.min(Duration::from_millis(50)));
    }
}

/// A thread named `name` running `f`, with this thread's context.
pub fn spawn<F, T>(name: String, f: F) -> std::io::Result<std::thread::JoinHandle<T>>
where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
{
    let ctx = current();
    std::thread::Builder::new().name(name).spawn(move || {
        if let Some(ctx) = ctx {
            enter(ctx);
        }
        f()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[test]
    fn a_thread_spawned_carries_the_log_and_the_stop() {
        let lines = Arc::new(Mutex::new(Vec::new()));
        let l = lines.clone();
        let ctx = Context {
            log: Arc::new(move |s: &str| l.lock().unwrap().push(s.to_string())),
            stop: Arc::new(AtomicBool::new(false)),
        };
        let stop = ctx.stop.clone();
        let t = std::thread::spawn(move || {
            enter(ctx);
            spawn("inner".into(), || {
                say("hello");
                while !stopped() {
                    sleep(Duration::from_secs(60));
                }
                say("stopped");
            })
            .unwrap()
            .join()
            .unwrap()
        });
        std::thread::sleep(Duration::from_millis(20));
        stop.store(true, Ordering::Relaxed);
        t.join().unwrap();
        assert_eq!(*lines.lock().unwrap(), ["hello", "stopped"]);
    }
}
