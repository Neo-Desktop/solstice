//! The wait census: every task the processor ran or put on a wait list, and for each one
//! waiting, what it waits on and where -- what a hang is read from.  An observer of the
//! processor ([`Census`]), fed by its wait, wake, dequeue, dispatch, traffic and exception
//! events; reported in the stop dump and by the control port's `report tasks`; carried in the
//! machine's snapshot (`CENS`), read offline by `solstice report`.

use std::cell::{Ref, RefCell};
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::rc::Rc;

use solstice_cpu_impi::address::{Frame, RealAddress, Tde, VirtualAddress};
use solstice_cpu_impi::system::observe::{Exception, Observer, Traffic, View, Wake, Waiting};
use solstice_cpu_impi::system::view::List;
use solstice_cpu_impi::system::{hex, Cpu, M48, VR};

/// A task's wait: on what, named how, from where, when.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WaitRec {
    pub q: u64,
    /// the address the waiting instruction named the object by
    pub va: u64,
    pub why: String,
    pub pc: u64,
    pub step: u64,
    /// the machine's time then
    pub time: u64,
    pub key: Option<(u8, Vec<u8>)>,
}

/// One queue's or counter's traffic: (step, task, instruction address) of the last send and
/// the last receive, and their counts.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct QTraffic {
    pub sends: u64,
    pub last_send: Option<(u64, Option<u64>, u64)>,
    pub recvs: u64,
    pub last_recv: Option<(u64, Option<u64>, u64)>,
}

/// The census's records.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct TaskCensus {
    /// Every TDE the dispatcher ran or a wait list took.
    pub tdes_seen: BTreeSet<u64>,
    /// Each waiting TDE's wait.
    pub waiting: BTreeMap<u64, WaitRec>,
    /// Per queue/counter (by the address it was named by): the processor's sends and receives.
    pub q_traffic: HashMap<u64, QTraffic>,
    /// The last program exceptions other than 12 (address translation): step, instruction
    /// address, task, code, why.
    pub exc_log: VecDeque<(u64, u64, Option<u64>, u8, String)>,
    /// The same for exceptions other than 12/4C/4E (the frequent ones), the last 400.
    pub exc_rare: VecDeque<(u64, u64, Option<u64>, u8, String)>,
    /// The last 4096 operand address-translation exceptions (12): step, instruction address,
    /// task, the address that did not translate.
    pub fault_log: VecDeque<(u64, u64, Option<u64>, u64)>,
    /// Per task: its last sends (step, queue/counter real, instruction address), newest last.
    pub task_sends: HashMap<u64, VecDeque<(u64, u64, u64)>>,
    /// Each TDE's last dispatch away (step, instruction address, the reason).
    pub t_left: HashMap<u64, (u64, u64, String)>,
}

/// The census as the processor's observer: the records behind a shared handle, so another
/// observer (given a clone) and the stop dump read what it gathers.
#[derive(Clone, Debug, Default)]
pub struct Census(Rc<RefCell<TaskCensus>>);

impl Census {
    /// The records, to read.
    pub fn records(&self) -> Ref<'_, TaskCensus> {
        self.0.borrow()
    }

    /// The census as the stop dump prints it ([`TaskCensus::report`]).
    pub fn report(&self, cpu: &Cpu, name: &dyn Fn(&Cpu, VirtualAddress) -> String) -> Vec<String> {
        self.0.borrow().report(cpu, name)
    }

    /// The records as a snapshot carries them.
    pub fn save(&self, w: &mut solstice_formats::state::Writer) {
        w.put(&*self.0.borrow());
    }

    /// The records a snapshot carried, read whole, replacing these.
    pub fn load(&self, r: &mut solstice_formats::state::Reader) -> Result<(), solstice_formats::state::StateError> {
        let census = r.get()?;
        r.finish()?;
        *self.0.borrow_mut() = census;
        Ok(())
    }
}

impl Observer for Census {
    fn wait(&mut self, view: &View<'_>, w: &Waiting<'_>) {
        let mut c = self.0.borrow_mut();
        let t = u64::from(w.tde.0.bits());
        c.tdes_seen.insert(t);
        c.waiting.insert(
            t,
            WaitRec { q: w.queue.bits().into(), va: w.named.bits(), why: w.instruction.to_string(), pc: view.at.bits(), step: view.cpu.steps, time: view.cpu.clock.time, key: w.key.map(|(ib, k)| (ib, k.to_vec())) },
        );
    }

    fn dequeued(&mut self, _view: &View<'_>, tde: Tde, queue: RealAddress) {
        let mut c = self.0.borrow_mut();
        let t = u64::from(tde.0.bits());
        if c.waiting.get(&t).is_some_and(|w| w.q == u64::from(queue.bits())) {
            c.waiting.remove(&t);
        }
    }

    fn wake(&mut self, _view: &View<'_>, tde: Tde, _by: Wake) {
        self.0.borrow_mut().waiting.remove(&u64::from(tde.0.bits()));
    }

    fn dispatch(&mut self, view: &View<'_>, from: Option<Tde>, to: Option<Tde>, why: &str) {
        let mut c = self.0.borrow_mut();
        if let Some(f) = from {
            c.t_left.insert(f.0.bits().into(), (view.cpu.steps, view.at.bits(), why.to_string()));
        }
        if let Some(t) = to {
            c.tdes_seen.insert(t.0.bits().into());
        }
    }

    fn traffic(&mut self, view: &View<'_>, tr: &Traffic) {
        let mut c = self.0.borrow_mut();
        let at = Some((view.cpu.steps, view.cpu.cur.map(u64::from), view.at.bits()));
        let key = tr.named.bits();
        let e = c.q_traffic.entry(key).or_default();
        if tr.send {
            e.sends += 1;
            e.last_send = at;
            if let Some(t) = view.cpu.cur.map(u64::from) {
                let l = c.task_sends.entry(t).or_default();
                if l.len() == 6 {
                    l.pop_front();
                }
                l.push_back((view.cpu.steps, key, view.at.bits()));
            }
        } else {
            e.recvs += 1;
            e.last_recv = at;
        }
    }

    fn exception(&mut self, view: &View<'_>, x: &Exception<'_>) -> solstice_cpu_impi::system::observe::Flow {
        let mut c = self.0.borrow_mut();
        let (steps, pc, cur) = (view.cpu.steps, x.at.bits(), view.cpu.cur.map(u64::from));
        if x.code == 0x12 {
            if c.fault_log.len() == 4096 {
                c.fault_log.pop_front();
            }
            c.fault_log.push_back((steps, pc, cur, x.va.map_or(0, |v| v.bits())));
        } else {
            if c.exc_log.len() == 64 {
                c.exc_log.pop_front();
            }
            c.exc_log.push_back((steps, pc, cur, x.code, x.why.to_string()));
            if x.code != 0x4C && x.code != 0x4E {
                if c.exc_rare.len() == 400 {
                    c.exc_rare.pop_front();
                }
                c.exc_rare.push_back((steps, pc, cur, x.code, x.why.to_string()));
            }
        }
        solstice_cpu_impi::system::observe::Flow::Run
    }
}

solstice_formats::state_struct!(WaitRec { q, va, why, pc, step, time, key });
solstice_formats::state_struct!(QTraffic { sends, last_send, recvs, last_recv });
solstice_formats::state_struct!(TaskCensus { tdes_seen, waiting, q_traffic, exc_log, exc_rare, fault_log, task_sends, t_left });

fn tde(t: u64) -> Tde {
    Tde(RealAddress::new(t as u32))
}

fn task_text(cur: Option<u64>) -> String {
    cur.map_or("(wait)".into(), |t| format!("{t:06X}"))
}

fn list_text(l: &[RealAddress]) -> String {
    l.iter().map(|t| format!("{:06X}", t.bits())).collect::<Vec<_>>().join(" ")
}

impl TaskCensus {
    /// The census as the stop dump prints it: every TDE seen, its state, and for a waiting one
    /// the object it waits on (counter: count/limit; queue: messages and their keys; the RECM
    /// search key), where it waited (`name`d, step, guest seconds ago), its SVL callers,
    /// and the object's traffic (last send / receive).
    pub fn report(&self, cpu: &Cpu, name: &dyn Fn(&Cpu, VirtualAddress) -> String) -> Vec<String> {
        const TOD_PER_S: f64 = 4_096_000_000.0;
        let at = |va: u64| name(cpu, VirtualAddress::new(va));
        let tasks = |q: u64| cpu.queue_elements(RealAddress::new(q as u32), List::Tasks).unwrap_or_default();
        let mut out = Vec::new();
        let ready: Vec<u64> = cpu
            .prime_tdq()
            .and_then(|p| cpu.queue_elements(p, List::Tasks).ok())
            .unwrap_or_default()
            .iter()
            .map(|r| u64::from(r.bits()))
            .collect();
        let mut all: BTreeSet<u64> = self.tdes_seen.iter().copied().collect();
        all.extend(self.waiting.keys().copied());
        all.extend(ready.iter().copied());
        out.push(format!(
            "   wait census: {} TDEs seen, {} on the prime TDQ ({}), {} waiting, current {}",
            all.len(),
            ready.len(),
            ready.iter().map(|t| format!("{t:06X}")).collect::<Vec<_>>().join(" "),
            self.waiting.len(),
            cpu.cur.map_or("(wait state)".into(), |t| format!("{t:06X}"))
        ));
        let mut by_q: BTreeMap<u64, Vec<u64>> = Default::default();
        for &t in &all {
            if t + 0x100 > cpu.ms {
                continue;
            }
            let onq = cpu.mem.u48(RealAddress::new((t + 0x16) as u32));
            let flags = cpu.mem.ram()[t as usize];
            let state = if Some(t) == cpu.cur.map(u64::from) {
                "RUNNING".to_string()
            } else if ready.contains(&t) {
                "ready".to_string()
            } else if let Some(w) = self.waiting.get(&t) {
                format!("WAIT {} on {:06X}", w.why, w.q)
            } else if flags & 0x04 != 0 {
                format!("on queue {onq:012X} (not a recorded wait)")
            } else {
                "not enqueued".to_string()
            };
            let b0 = cpu.mem.u48(RealAddress::new((t + 0x32) as u32));
            let iar = cpu.mem.u16(RealAddress::new((t + 0x30) as u32)) as u64;
            let saved = at((b0 & !0xFFFF & M48) | iar);
            out.push(format!(
                "     TDE {t:06X} {:<14} pri {:08X} flags {flags:02X} b1 {:02X} +14 {:02X}  {state}  saved IAR {saved}",
                cpu.task_name(tde(t)),
                cpu.mem.u32(RealAddress::new((t + 8) as u32)),
                cpu.mem.ram()[t as usize + 1],
                cpu.mem.ram()[t as usize + 0x14]
            ));
            if state == "not enqueued" {
                if let Some((st, pc, why)) = self.t_left.get(&t) {
                    out.push(format!("         last dispatched away at step {st} from {} ({pc:012X}) ({why})", at(*pc)));
                }
            }
            if let Some(w) = self.waiting.get(&t) {
                let ago = cpu.clock.time.saturating_sub(w.time) as f64 / TOD_PER_S;
                out.push(format!(
                    "         waited at {} step {} ({ago:.2} guest s ago), TDE+16 (on queue) {onq:012X}{}",
                    at(w.pc),
                    w.step,
                    match &w.key {
                        Some((ib, k)) => format!(" search {:X} key {}", ib & 0xE, hex(k)),
                        None => String::new(),
                    }
                ));
                if let Some(l) = self.task_sends.get(&t) {
                    let v: Vec<String> = l.iter().map(|(st, q, pc)| format!("{q:06X} at step {st} from {}", at(*pc))).collect();
                    out.push(format!("         its last sends: {}", v.join("; ")));
                }
                for c in cpu.cre_chain(tde(t)) {
                    if cpu.mem.ram()[c.index() + 8] & 0x80 != 0 {
                        let st = cpu.mem.u32(c + 8) as u64;
                        let ent0 = (st >> 16) & 0xFF;
                        let (first, cnt) = ((ent0 >> 4) as usize, (ent0 & 15) as usize + 1);
                        let has_b0 = (0..cnt).any(|k| (first + k) & 15 == 0);
                        let ciar = cpu.mem.u16(c + 0xC) as u64;
                        let who = if has_b0 { at((cpu.mem.u48(c + 0xE) & !0xFFFF & M48) | ciar) } else { format!("IAR {ciar:04X}") };
                        out.push(format!("         SVL caller {who}  (CRE {c:06X}, +74 {:04X})", cpu.mem.u16(c + 0x74)));
                    }
                }
                by_q.entry(w.q).or_default().push(t);
            }
        }
        out.push(format!("   program exceptions other than 12, the last {}:", self.exc_log.len()));
        for (st, pc, cur, code, why) in &self.exc_log {
            out.push(format!("     step {st} code {code:02X} at {} task {}: {why}", at(*pc), task_text(*cur)));
        }
        out.push(format!("   program exceptions other than 12/4C/4E, the last {}:", self.exc_rare.len()));
        for (st, pc, cur, code, why) in &self.exc_rare {
            out.push(format!("     RARE step {st} code {code:02X} at {} task {}: {why}", at(*pc), task_text(*cur)));
        }
        out.push(format!("   operand address-translation exceptions (12), the last {}:", self.fault_log.len()));
        for (st, pc, cur, va) in &self.fault_log {
            out.push(format!("     step {st} at {} task {}: {va:012X}", at(*pc), task_text(*cur)));
        }
        // every frame by its PD entry's byte 0, +0D, pin count (byte 4) non-zero and the
        // processor's change bit
        let pd = cpu.mem.u48(RealAddress::new(0x1A)) & 0xFFFF_FFFF;
        let frames = cpu.ms >> 9;
        if pd >= 0x1000 && pd + 32 * frames <= cpu.ms {
            let mut hist: BTreeMap<(u8, u8, bool, bool), u64> = BTreeMap::new();
            for f in 0..frames {
                let a = (pd + 32 * f) as usize;
                let b = &cpu.mem.ram()[a..a + 32];
                let chg = cpu.chg.contains(Frame::new(f as u32));
                *hist.entry((b[0], b[0x0D], b[4] != 0, chg)).or_default() += 1;
            }
            let mut v: Vec<_> = hist.into_iter().collect();
            v.sort_by_key(|e| std::cmp::Reverse(e.1));
            out.push(format!("   FRAMES: {frames} at PD {pd:#x}; by (byte0, +0D, pinned, chg), most first:"));
            for chunk in v.chunks(6) {
                out.push(format!(
                    "     {}",
                    chunk.iter().map(|((b0, d, p, c), n)| format!("{b0:02X}/{d:02X}{}{} x{n}", if *p { "/pin" } else { "" }, if *c { "/chg" } else { "" })).collect::<Vec<_>>().join("  ")
                ));
            }
        }
        out.push(format!("   waited-on objects: {}", by_q.len()));
        for (q, ts) in by_q {
            if q + 0x20 > cpu.ms {
                continue;
            }
            let d = cpu.mem.ram()[q as usize];
            let qva = self.waiting.get(&ts[0]).map(|w| w.va).unwrap_or(VR | q);
            let head = hex(&cpu.mem.ram()[q as usize..q as usize + 0x18]);
            let mut line = format!(
                "     {q:06X} (VA {qva:012X} {}) descriptor {d:02X}  waiters on its list: {}  (census: {})",
                at(qva),
                list_text(&tasks(q)),
                ts.iter().map(|t| format!("{t:06X}")).collect::<Vec<_>>().join(" ")
            );
            let why = self.waiting.get(&ts[0]).map(|w| w.why.as_str()).unwrap_or_default();
            if why == "RECC" {
                line.push_str(&format!("  counter {:04X} limit {:04X}", cpu.mem.u16(RealAddress::new((q + 8) as u32)), cpu.mem.u16(RealAddress::new((q + 10) as u32))));
            } else {
                let msgs = cpu.queue_elements(RealAddress::new(q as u32), List::Messages).unwrap_or_default();
                let klen = cpu.mem.ram()[q as usize + 9] as usize + 1;
                let ks: Vec<String> = msgs
                    .iter()
                    .take(8)
                    .map(|m| format!("{:06X}:{}", m.bits(), hex(&cpu.mem.ram()[m.index() + 8..m.index() + 8 + klen])))
                    .collect();
                line.push_str(&format!("  messages {} (key length {klen}) {}", msgs.len(), ks.join(" ")));
            }
            out.push(line);
            out.push(format!("         header {head}"));
            // the object's page may have moved since the wait (a pageable queue written out and
            // read back into another frame): where its address leads now, and what is there
            match cpu.translate(VirtualAddress::new(qva)).map(|r| u64::from(r.bits())) {
                Some(now) if now != q => {
                    out.push(format!(
                        "         MOVED: {qva:012X} now translates to real {now:06X}: descriptor {:02X}, waiters {}, header {}",
                        cpu.mem.ram()[now as usize],
                        list_text(&tasks(now)),
                        hex(&cpu.mem.ram()[now as usize..now as usize + 0x18])
                    ));
                }
                Some(_) => {}
                None => out.push(format!("         MOVED: {qva:012X} does not translate now (its page is not in main storage)")),
            }
            match self.q_traffic.get(&(qva & M48)).or_else(|| self.q_traffic.get(&(VR | q))) {
                Some(tr) => {
                    let f = |x: Option<(u64, Option<u64>, u64)>| match x {
                        Some((st, cur, pc)) => format!("step {st} by {} at {}", cur.map_or("(wait)".into(), |t| format!("TDE {t:06X} {}", cpu.task_name(tde(t)))), at(pc)),
                        None => "never".into(),
                    };
                    out.push(format!("         sends {} (last {}); receives {} (last {})", tr.sends, f(tr.last_send), tr.recvs, f(tr.last_recv)));
                }
                None => out.push("         no send or receive by the processor since the start".into()),
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_census_saves_and_reads_back_as_the_same_records() {
        let a = Census::default();
        {
            let mut c = a.0.borrow_mut();
            c.tdes_seen.insert(0xD37200);
            c.waiting.insert(0xD37200, WaitRec { q: 1, va: 2, why: "RECM".into(), pc: 3, step: 4, time: 5, key: Some((1, vec![9])) });
            c.q_traffic.insert(7, QTraffic { sends: 1, last_send: Some((1, None, 2)), recvs: 0, last_recv: None });
            c.exc_rare.push_back((1, 2, Some(3), 0x18, "why".into()));
        }
        let bytes = |c: &Census| {
            let mut w = solstice_formats::state::Writer::new();
            c.save(&mut w);
            w.into_bytes()
        };
        let b = Census::default();
        b.load(&mut solstice_formats::state::Reader::new(&bytes(&a), "CENS")).unwrap();
        assert_eq!(*a.records(), *b.records());
        assert_eq!(bytes(&a), bytes(&b));
    }
}
