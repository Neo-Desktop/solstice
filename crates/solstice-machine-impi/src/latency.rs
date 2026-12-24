//! When the machine's units answer: the steps between an operation and what it brings back.
//!
//! The CISC machine runs on the processor's instruction count, so a unit's reply, an
//! acknowledgement or an op-end is posted a number of steps after the operation that asked for
//! it.  No delay here is a measurement of a real unit; each is a figure that keeps the licensed
//! internal code's own ordering (its tasks run in between, its timeouts do not fire) and is the
//! same in every run.  One figure per unit kind:

/// The service processor's reply to a CE message (function `fn | 0x80`).
pub const SP_REPLY_STEPS: u64 = 100;
/// The service processor's start message (CE 0x70) after the system's OLC request (CF 0x71).
pub const SP_START_STEPS: u64 = 200;
/// The scripted operator's press, after the system's last 0x14F enabling the function.
pub const OPERATOR_DELAY: u64 = 20_000;
/// The IOP's answer: an IPL message, the BUIP, an op-end on a tape IPL.
pub const IOP_REPLY_STEPS: u64 = 300;
/// The IOP's op-end to an asynchronous IPCF request (`0D r,7`) on a disk IPL, the run-time
/// licensed internal code: [`IOP_REPLY_STEPS`] starves the equal-priority tasks queued behind
/// the requester (the machine-services task first runs after the service tools' first message
/// to it, and its start clears its queue, so the service tools wait for ever); 30,000 still
/// loses the message, 50,000 does not.  The tape IPL keeps [`IOP_REPLY_STEPS`]; the disk's
/// synchronous requests (`0D r,8`) end after [`SYNC_REQUEST_STEPS`].
pub const IOP_REPLY_STEPS_RUNTIME: u64 = 100_000;
/// The end of a synchronous IPCF request (`0D r,8` command 01: the run-time licensed internal
/// code's storage I/O, a page-in above all), for which its issuing task waits in the
/// instruction while the other ready tasks run; a task queued behind it at equal priority must
/// run before the end comes.  10,000 steps is 10 ms at the instruction clock, the order of a
/// disk access: an order of magnitude, not a measured latency.
pub const SYNC_REQUEST_STEPS: u64 = 10_000;

/// The 2617's records sent up after op-ends it posted in the same pass (an XID the port ended
/// 0x33002a58 because the remote's SABME arrived, then the SABME's 0x4d00): the licensed internal
/// code must see the op-end before the record, or the connect finds the XID still outstanding.
/// Posted at the same step, the record was taken first.
pub const LAN_END_FIRST_STEPS: u64 = 100_000;
