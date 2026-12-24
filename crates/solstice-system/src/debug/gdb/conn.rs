//! One GDB connection: its packets answered through the controlling [`DebugClient`].  All-stop,
//! one process, one thread (thread 1); memory is the guest's effective addresses.
//!
//! Stop replies: an execute breakpoint `T05` (with `swbreak:` when the client said it takes it),
//! a step and an attach `T05`, a data watchpoint `T05` with `watch:`/`rwatch:`/`awatch:` and the
//! accessed address (reported after the accessing instruction executed; GDB, which takes a
//! PowerPC watchpoint to stop before the access, then removes it and steps once, and that step
//! is answered where the pause stands, executing nothing), the interrupt `T02`
//! (SIGINT), a native condition's stop `T05` and a fault -- a trap the machine could not
//! service, or the run stopping under the pause -- `T0b` (SIGSEGV), each with `thread:1` and
//! the PC expedited, the condition's or the fault's text sent first as console output.  The
//! run's end is `W00`.  `k` and `D` both let the machine go (`D` answers `OK`): the client
//! detaches, its breakpoints removed, and the run goes on.

use std::collections::{BTreeMap, VecDeque};
use std::io::Write;
use std::net::TcpStream;
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::Duration;

use super::packet::{frame, from_hex, parse_hex, to_hex, Event};
use super::target;
use crate::debug::{
    BreakpointId, BreakpointSpec, BreakpointTarget, Command, DebugClient, DebugError, DebugHandle, PauseReason, Reply, StopRecord,
};

/// The packet size the server declares (`qSupported`), in hex there.
pub const PACKET_SIZE: usize = 0x4000;
/// The most bytes one `m` returns: its hex fits the packet.
pub const READ_REPLY_MAX: u64 = ((PACKET_SIZE - 32) / 2) as u64;
/// The page the effective-address reads are split at when the whole range does not translate.
const PAGE: u64 = 4096;
/// How often a wait for the machine looks at the connection.
const POLL: Duration = Duration::from_millis(50);
/// The packets kept while the machine runs; one more ends the connection.
pub const QUEUED_MAX: usize = 64;

/// What the reader thread passes on.
#[derive(Debug)]
pub enum Input {
    Event(Event),
    /// The client went away.
    Closed,
}

/// Why a watchpoint stops, as GDB set it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WatchKind {
    /// `Z2`: a write.
    Write,
    /// `Z3`: a read.
    Read,
    /// `Z4`: either.
    Access,
}

/// What a packet asks of the connection.
enum Next {
    /// Send this reply.
    Reply(String),
    /// Run on, and reply with the next stop.
    Continue,
    /// Step one instruction, and reply with its stop.
    Step,
    /// Answer `?` once the machine is paused.
    Query,
    /// Send this reply (if any), then end the connection.
    Close(Option<String>),
}

/// The connection's state.
pub struct Conn {
    out: TcpStream,
    input: Receiver<Input>,
    pub(super) handle: DebugHandle,
    pub(super) client: Option<DebugClient>,
    /// Acknowledgement mode (until `QStartNoAckMode`).
    ack: bool,
    last_sent: Vec<u8>,
    /// The client takes `Exx;text` error replies (`QEnableErrorStrings`), else `E.text`.
    error_strings: bool,
    /// The client said it takes the `swbreak` stop reason.
    swbreak: bool,
    /// GDB's breakpoints (`Z0`/`Z1`), by address, and the backend's number for each.
    pub(super) breaks: BTreeMap<u64, BreakpointId>,
    /// GDB's watchpoints, by (kind, address, length), and the backend's number for each.
    pub(super) watches: BTreeMap<(u8, u64, u64), u32>,
    /// Packets that arrived while the machine ran, answered after its stop.
    queued: VecDeque<Vec<u8>>,
    /// After a watchpoint's stop: its number, and whether the client has since removed it.
    /// GDB treats a PowerPC watchpoint as stopping BEFORE the access: it removes its
    /// watchpoints and single-steps over the instruction.  The pause is already after it, so
    /// that one step is answered with the pause as it stands, executing nothing.
    pub(super) step_over: Option<(u32, bool)>,
    /// Why the client cannot control the machine (another controls it).
    busy: Option<String>,
}

impl Conn {
    pub fn new(out: TcpStream, input: Receiver<Input>, handle: DebugHandle) -> Conn {
        Conn {
            out,
            input,
            handle,
            client: None,
            ack: true,
            last_sent: Vec::new(),
            error_strings: false,
            swbreak: false,
            breaks: BTreeMap::new(),
            watches: BTreeMap::new(),
            queued: VecDeque::new(),
            step_over: None,
            busy: None,
        }
    }

    /// Attach (pausing the machine) and answer packets until the client goes.  Dropping the
    /// client at the end detaches it.
    pub fn serve(mut self) {
        match self.handle.attach("gdb", true) {
            Ok(c) => self.client = Some(c),
            Err(e) => self.busy = Some(e.to_string()),
        }
        loop {
            let input = match self.queued.pop_front() {
                Some(p) => Input::Event(Event::Packet(p)),
                None => match self.input.recv() {
                    Ok(i) => i,
                    Err(_) => break,
                },
            };
            let ok = match input {
                Input::Closed => break,
                Input::Event(Event::Packet(p)) => self.packet(&p),
                Input::Event(Event::Bad(_)) => !self.ack || self.raw(b"-"),
                Input::Event(Event::Nak) => {
                    let again = self.last_sent.clone();
                    !self.ack || again.is_empty() || self.raw(&again)
                }
                Input::Event(Event::Ack) | Input::Event(Event::Interrupt) => true,
            };
            if !ok {
                break;
            }
        }
        if let Some(c) = self.client.take() {
            let _ = c.detach();
        }
        solstice_host::net::end_connection(&self.out);
    }

    fn raw(&mut self, bytes: &[u8]) -> bool {
        self.out.write_all(bytes).and_then(|_| self.out.flush()).is_ok()
    }

    /// Send a packet (kept for a `-`).
    pub(super) fn send(&mut self, payload: &str) -> bool {
        let wire = frame(payload.as_bytes());
        let ok = self.raw(&wire);
        self.last_sent = wire;
        ok
    }

    /// Console output (`O` packets) for the client to show.
    pub(super) fn console(&mut self, text: &str) -> bool {
        text.as_bytes().chunks(READ_REPLY_MAX as usize / 2).all(|c| {
            let p = format!("O{}", to_hex(c));
            self.send(&p)
        })
    }

    /// An error reply the client shows: `Exx;hex` for a client that asked for error strings,
    /// else `E.text`.
    pub(super) fn error(&self, code: u8, text: &str) -> String {
        if self.error_strings {
            format!("E{code:02x};{}", to_hex(text.as_bytes()))
        } else {
            format!("E.{}", text.replace(['$', '#', '}', '*'], " "))
        }
    }

    pub(super) fn debug_error(&self, e: &DebugError) -> String {
        let code = match e.kind {
            "unmapped" => 0x0e,
            "refused" => 0x01,
            "bad-request" => 0x16,
            _ => 0x05,
        };
        self.error(code, &e.to_string())
    }

    /// A packet in: acknowledged, answered.  `false` ends the connection.
    fn packet(&mut self, p: &[u8]) -> bool {
        if self.ack && !self.raw(b"+") {
            return false;
        }
        let next = match &self.busy {
            Some(why) => {
                let why = why.clone();
                match p.first() {
                    Some(b'D') | Some(b'k') => Next::Close(Some("OK".into())),
                    _ => Next::Reply(self.error(0x10, &why)),
                }
            }
            None => self.dispatch(p),
        };
        match next {
            Next::Reply(r) => {
                let ok = self.send(&r);
                if p == b"QStartNoAckMode" && r == "OK" {
                    self.ack = false;
                }
                ok
            }
            Next::Continue => self.resume(false),
            Next::Step => self.resume(true),
            Next::Query => self.query(),
            Next::Close(r) => {
                if let Some(r) = r {
                    self.send(&r);
                }
                false
            }
        }
    }

    pub(super) fn client(&self) -> &DebugClient {
        self.client.as_ref().expect("an attached connection")
    }

    /// A command to the backend, answered within `timeout`.
    pub(super) fn command(&self, cmd: Command) -> Result<Reply, DebugError> {
        self.client().send_timeout(cmd, Duration::from_secs(30))
    }

    fn dispatch(&mut self, p: &[u8]) -> Next {
        let text = String::from_utf8_lossy(p).into_owned();
        let (head, rest) = (p.first().copied().unwrap_or(0), &p[p.len().min(1)..]);
        match head {
            b'?' => Next::Query,
            b'g' => Next::Reply(self.read_all()),
            b'G' => Next::Reply(self.write_all(rest)),
            b'p' => Next::Reply(self.read_one(rest)),
            b'P' => Next::Reply(self.write_one(rest)),
            b'm' => Next::Reply(self.read_memory(rest)),
            b'M' | b'X' => Next::Reply(self.write_memory(head, rest)),
            b'c' | b'C' => Next::Continue,
            b's' | b'S' => Next::Step,
            b'Z' | b'z' => Next::Reply(self.breakpoint(head == b'Z', rest)),
            b'H' | b'T' => Next::Reply("OK".into()),
            b'D' => Next::Close(Some(self.detach())),
            b'k' => {
                self.detach();
                Next::Close(None)
            }
            _ => self.query_packet(&text),
        }
    }

    fn query_packet(&mut self, text: &str) -> Next {
        let reply = |s: &str| Next::Reply(s.to_string());
        if let Some(features) = text.strip_prefix("qSupported") {
            self.swbreak = features.split([':', ';']).any(|f| f == "swbreak+");
            return Next::Reply(format!(
                "PacketSize={PACKET_SIZE:x};qXfer:features:read+;QStartNoAckMode+;vContSupported+;swbreak+"
            ));
        }
        if let Some(rest) = text.strip_prefix("qXfer:features:read:") {
            return Next::Reply(self.features(rest));
        }
        if let Some(hex) = text.strip_prefix("qRcmd,") {
            let line = from_hex(hex.as_bytes()).map(|b| String::from_utf8_lossy(&b).into_owned());
            return Next::Reply(match line {
                Some(line) => {
                    let out = self.monitor(line.trim());
                    if !out.is_empty() && !self.console(&out) {
                        return Next::Close(None);
                    }
                    "OK".into()
                }
                None => self.error(0x16, "qRcmd: the command is not hex"),
            });
        }
        if let Some(actions) = text.strip_prefix("vCont;") {
            return self.vcont(actions);
        }
        match text {
            "QStartNoAckMode" => reply("OK"),
            "QEnableErrorStrings" => {
                self.error_strings = true;
                reply("OK")
            }
            "vCont?" => reply("vCont;c;C;s;S"),
            "vCtrlC" => {
                self.client().interrupt();
                reply("OK")
            }
            "qAttached" | "qAttached:1" => reply("1"),
            "qC" => reply("QC1"),
            "qfThreadInfo" => reply("m1"),
            "qsThreadInfo" => reply("l"),
            "qOffsets" => reply("Text=0;Data=0;Bss=0"),
            "qSymbol::" => reply("OK"),
            "qHostInfo" | "qProcessInfo" => {
                let triple = to_hex(b"powerpc64-unknown-unknown");
                Next::Reply(format!("{}triple:{triple};endian:big;ptrsize:8;", if text == "qProcessInfo" { "pid:1;" } else { "" }))
            }
            _ => reply(""),
        }
    }

    /// `vCont;ACTION[:thread];...`: a step when an action for thread 1 (or every thread) steps,
    /// else a continue.
    fn vcont(&mut self, actions: &str) -> Next {
        let mut step = None;
        for a in actions.split(';') {
            let (what, thread) = a.split_once(':').map_or((a, None), |(w, t)| (w, Some(t)));
            let ours = thread.map_or(true, |t| matches!(t, "1" | "01" | "-1" | "p1.1" | "p1.-1"));
            if !ours {
                continue;
            }
            match what.as_bytes().first() {
                Some(b's') | Some(b'S') => step = step.or(Some(true)),
                Some(b'c') | Some(b'C') => step = step.or(Some(false)),
                _ => return Next::Reply(self.error(0x16, &format!("vCont: {what} is not served"))),
            }
        }
        match step {
            Some(true) => Next::Step,
            Some(false) => Next::Continue,
            None => Next::Reply(self.error(0x16, "vCont: no action for thread 1")),
        }
    }

    fn features(&self, rest: &str) -> String {
        let Some((annex, range)) = rest.split_once(':') else { return "E16".into() };
        let Some((off, len)) = range.split_once(',') else { return "E16".into() };
        let (Some(off), Some(len)) = (parse_hex(off.as_bytes()), parse_hex(len.as_bytes())) else { return "E16".into() };
        if annex != "target.xml" {
            return "E00".into();
        }
        let xml = target::target_xml();
        let from = (off as usize).min(xml.len());
        let to = from.saturating_add(len as usize).min(xml.len());
        format!("{}{}", if to < xml.len() { 'm' } else { 'l' }, &xml[from..to])
    }

    fn read_all(&self) -> String {
        let regs: Vec<_> = target::layout().iter().map(|r| r.register).collect();
        match self.command(Command::ReadRegisters(regs)) {
            Ok(Reply::Registers(v)) => target::encode_all(&v.iter().map(|(_, x)| *x).collect::<Vec<_>>()),
            Ok(_) => "E05".into(),
            Err(e) => self.debug_error(&e),
        }
    }

    fn read_one(&self, rest: &[u8]) -> String {
        let Some(r) = parse_hex(rest).and_then(|n| target::register(n as usize)) else { return "E00".into() };
        match self.command(Command::ReadRegisters(vec![r.register])) {
            Ok(Reply::Registers(v)) if v.len() == 1 => target::encode(v[0].1, r.bits),
            Ok(_) => "E05".into(),
            Err(e) => self.debug_error(&e),
        }
    }

    /// A write's refusal below write access, checked before the request is parsed.
    pub(super) fn write_refused(&self, what: &str) -> Option<String> {
        self.write_refusal_text(what).map(|t| self.error(0x01, &t))
    }

    fn write_all(&self, rest: &[u8]) -> String {
        if let Some(r) = self.write_refused("register write") {
            return r;
        }
        let Some(values) = target::decode_all(rest) else { return self.error(0x16, "G: not the register file's layout") };
        let writes: Vec<_> = target::layout().iter().zip(values).map(|(r, v)| (r.register, v)).collect();
        self.mutation_registers(writes)
    }

    fn write_one(&self, rest: &[u8]) -> String {
        if let Some(r) = self.write_refused("register write") {
            return r;
        }
        let Some(eq) = rest.iter().position(|b| *b == b'=') else { return self.error(0x16, "P: want n=value") };
        let Some(r) = parse_hex(&rest[..eq]).and_then(|n| target::register(n as usize)) else { return "E00".into() };
        let Some(v) = target::decode(&rest[eq + 1..], r.bits) else { return self.error(0x16, "P: the value is not the register's width") };
        self.mutation_registers(vec![(r.register, v)])
    }

    /// `m addr,len`: the bytes at the effective address.  When the whole range does not
    /// translate, the part before the first page that does not (an error when that is none).
    fn read_memory(&self, rest: &[u8]) -> String {
        let Some((ea, len)) = addr_len(rest) else { return "E16".into() };
        if len == 0 {
            return String::new();
        }
        let len = len.min(READ_REPLY_MAX);
        match self.command(Command::ReadEffective { ea, len }) {
            Ok(Reply::Bytes(b)) => return to_hex(&b),
            Err(e) if e.kind == "unmapped" => {}
            Err(e) => return self.debug_error(&e),
            Ok(_) => return "E05".into(),
        }
        let mut got = Vec::new();
        let mut at = ea;
        while (at.wrapping_sub(ea)) < len {
            let n = (PAGE - at % PAGE).min(len - at.wrapping_sub(ea));
            match self.command(Command::ReadEffective { ea: at, len: n }) {
                Ok(Reply::Bytes(b)) => got.extend(b),
                _ => break,
            }
            at = at.wrapping_add(n);
        }
        if got.is_empty() {
            if self.error_strings {
                return self.error(0x0e, &format!("[{ea:#x}, +{len:#x}): the address does not translate"));
            }
            return "E0e".into();
        }
        to_hex(&got)
    }

    /// `M addr,len:hex` / `X addr,len:binary`: a guarded effective-address write, all or nothing.
    fn write_memory(&self, head: u8, rest: &[u8]) -> String {
        if let Some(r) = self.write_refused("memory write") {
            return r;
        }
        let Some(colon) = rest.iter().position(|b| *b == b':') else { return self.error(0x16, "M: want addr,len:bytes") };
        let Some((ea, len)) = addr_len(&rest[..colon]) else { return self.error(0x16, "M: want addr,len:bytes") };
        let data = if head == b'M' { from_hex(&rest[colon + 1..]) } else { Some(rest[colon + 1..].to_vec()) };
        let Some(data) = data.filter(|d| d.len() as u64 == len) else { return self.error(0x16, "M: the bytes are not the length given") };
        if data.is_empty() {
            return "OK".into();
        }
        self.mutation_memory(ea, data)
    }

    /// `Z`/`z` `type,addr,kind`: 0 and 1 the backend's execute breakpoints (never written into
    /// guest memory), 2-4 its data watchpoints.
    fn breakpoint(&mut self, insert: bool, rest: &[u8]) -> String {
        let text = String::from_utf8_lossy(rest);
        let mut parts = text.split([',', ';']);
        let (Some(kind), Some(addr), Some(len)) = (parts.next(), parts.next().and_then(|a| parse_hex(a.as_bytes())), parts.next().and_then(|k| parse_hex(k.as_bytes())))
        else {
            return self.error(0x16, "Z: want type,addr,kind");
        };
        match (kind, insert) {
            ("0" | "1", true) => {
                if self.breaks.contains_key(&addr) {
                    return "OK".into();
                }
                match self.command(Command::BreakAdd(BreakpointSpec::at(BreakpointTarget::Effective(addr)))) {
                    Ok(Reply::Breakpoint(b)) => {
                        self.breaks.insert(addr, b.id);
                        "OK".into()
                    }
                    Ok(_) => "E05".into(),
                    Err(e) => self.debug_error(&e),
                }
            }
            ("0" | "1", false) => match self.breaks.remove(&addr) {
                Some(id) => match self.command(Command::BreakRemove(id)) {
                    Ok(_) => "OK".into(),
                    Err(e) => self.debug_error(&e),
                },
                None => "OK".into(),
            },
            ("2" | "3" | "4", _) => {
                let watch = match kind {
                    "2" => WatchKind::Write,
                    "3" => WatchKind::Read,
                    _ => WatchKind::Access,
                };
                self.watchpoint(insert, watch, addr, len)
            }
            _ => String::new(),
        }
    }

    fn detach(&mut self) -> String {
        self.breaks.clear();
        self.watches.clear();
        match self.client.take() {
            Some(c) => match c.detach() {
                Ok(_) => "OK".into(),
                Err(e) => self.debug_error(&e),
            },
            None => "OK".into(),
        }
    }

    /// `?`: the pause the machine stands at; when it runs (a client attached between IPLs),
    /// the interrupt raised and the next pause awaited.
    fn query(&mut self) -> bool {
        if self.handle.gone() {
            return self.send("W00");
        }
        if let (Some(rec), crate::debug::DebugState::Paused(_)) = (self.handle.last_stop(), self.handle.state()) {
            let r = self.stop_reply(&rec);
            return self.send(&r);
        }
        let epoch = self.handle.epoch();
        self.client().interrupt();
        self.await_stop(epoch)
    }

    /// Run on (`step`: one instruction) and reply with the stop.
    fn resume(&mut self, step: bool) -> bool {
        if let (true, Some((_, true))) = (step, self.step_over) {
            self.step_over = None;
            if let Some(mut rec) = self.handle.last_stop() {
                rec.reason = PauseReason::SingleStep;
                let r = self.stop_reply(&rec);
                return self.send(&r);
            }
        }
        self.step_over = None;
        if step {
            let rx = match self.client().post(Command::Step { count: 1 }) {
                Ok(rx) => rx,
                Err(e) => return self.ended_or(&e),
            };
            loop {
                match rx.recv_timeout(POLL) {
                    Ok(Ok(Reply::Stopped(rec))) => return self.report(&rec),
                    Ok(Ok(_)) => return self.send("E05"),
                    Ok(Err(e)) => return self.ended_or(&e),
                    Err(RecvTimeoutError::Disconnected) => return self.send("W00"),
                    Err(RecvTimeoutError::Timeout) => {
                        if !self.while_running() {
                            return false;
                        }
                    }
                }
            }
        }
        let epoch = self.handle.epoch();
        match self.command(Command::Continue) {
            Ok(_) => self.await_stop(epoch),
            Err(e) => self.ended_or(&e),
        }
    }

    fn ended_or(&mut self, e: &DebugError) -> bool {
        if e.kind == "gone" || self.handle.gone() {
            return self.send("W00");
        }
        let r = self.debug_error(e);
        self.send(&r)
    }

    /// Wait for a pause after `epoch`, the connection watched for the interrupt.
    fn await_stop(&mut self, epoch: u64) -> bool {
        loop {
            if let Some((_, rec)) = self.handle.wait_stop(epoch, POLL) {
                return self.report(&rec);
            }
            if self.handle.gone() {
                return self.send("W00");
            }
            if !self.while_running() {
                return false;
            }
        }
    }

    /// What arrived while the machine runs: the interrupt raised, packets kept for after the
    /// stop.  `false` when the client went.
    fn while_running(&mut self) -> bool {
        while let Ok(i) = self.input.try_recv() {
            match i {
                Input::Closed => {
                    // the server shut down (the run ended) or the client went: the end told when it is the run's
                    for _ in 0..10 {
                        if self.handle.gone() {
                            self.send("W00");
                            break;
                        }
                        std::thread::sleep(POLL);
                    }
                    return false;
                }
                Input::Event(Event::Interrupt) => self.client().interrupt(),
                Input::Event(Event::Packet(p)) => {
                    if self.ack && !self.raw(b"+") {
                        return false;
                    }
                    if p == b"vCtrlC" {
                        self.client().interrupt();
                        if !self.send("OK") {
                            return false;
                        }
                    } else if self.queued.len() >= QUEUED_MAX {
                        let why = format!("E.refused: more than {QUEUED_MAX} packets sent while the machine runs");
                        self.send(&why);
                        return false;
                    } else {
                        self.queued.push_back(p);
                    }
                }
                Input::Event(Event::Bad(_)) => {
                    if self.ack && !self.raw(b"-") {
                        return false;
                    }
                }
                Input::Event(_) => {}
            }
        }
        true
    }

    /// A stop told: its text first for a condition or a fault, then the stop reply.
    fn report(&mut self, rec: &StopRecord) -> bool {
        self.step_over = match &rec.reason {
            PauseReason::Watchpoint(hit) => Some((hit.watchpoint, false)),
            _ => None,
        };
        let note = match &rec.reason {
            PauseReason::Condition(why) => Some(format!("solstice: stopped: {why}\n")),
            PauseReason::Fault(why) => Some(format!("solstice: fault: {why}\n")),
            PauseReason::Breakpoint(id) if !self.breaks.values().any(|b| b == id) => Some(format!("solstice: breakpoint #{id} at {:#x}\n", rec.pc)),
            _ => None,
        };
        if let Some(n) = note {
            if !self.console(&n) {
                return false;
            }
        }
        let r = self.stop_reply(rec);
        self.send(&r)
    }

    /// The stop reply for a pause.
    pub(super) fn stop_reply(&self, rec: &StopRecord) -> String {
        let (signal, why) = match &rec.reason {
            PauseReason::Interrupt => (2, String::new()),
            PauseReason::Fault(_) => (11, String::new()),
            PauseReason::Breakpoint(_) if self.swbreak => (5, "swbreak:;".to_string()),
            PauseReason::Watchpoint(hit) => {
                let set = self.watches.iter().find(|(_, id)| **id == hit.watchpoint).map(|(k, _)| *k);
                let name = match set.map(|(k, _, _)| k) {
                    Some(2) => "watch",
                    Some(3) => "rwatch",
                    Some(4) => "awatch",
                    _ if hit.store => "watch",
                    _ => "rwatch",
                };
                // the address inside the client's watched range (an access may begin before it)
                let at = set.map_or(hit.ea, |(_, addr, _)| hit.ea.max(addr));
                (5, format!("{name}:{at:x};"))
            }
            _ => (5, String::new()),
        };
        format!("T{signal:02x}{why}thread:1;{:02x}:{};", target::PC, target::encode(rec.pc, 64))
    }
}

/// `addr,len` in hex.
fn addr_len(text: &[u8]) -> Option<(u64, u64)> {
    let comma = text.iter().position(|b| *b == b',')?;
    Some((parse_hex(&text[..comma])?, parse_hex(&text[comma + 1..])?))
}
