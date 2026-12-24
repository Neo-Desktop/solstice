//! The answers at the image's sites: a declared patch, an I/O declaration, the service
//! processor's interface, the interface object's construction, the static-directory gate, the
//! log record.  Each reads the guest's registers, asks the machine, writes the reply back and
//! returns to the caller; what it did is said through the system's [`Effects`].

use solstice_machine_ppcas::PowerPcMachine;
use solstice_formats::ebcdic;
use solstice_machine_ppcas::machine::{Machine, Register};
use solstice_sp::AckReply;

use solstice_media::site_rules::signed_hex;

use crate::behaviours::{self, StaticDirectoryGate};
use crate::image::{Effects, Environment, M64};
use crate::interface::{self, InterfaceCall, INTERFACE_SITES};
use crate::io_declarations::MachineView;

/// The service processor's message types the environment looks at itself.
const CE_TOD_READ: u32 = 0x40;
const CE_TOD_WRITE: u32 = 0x41;
const CE_SRC_DISPLAY: u32 = 0x4A;
const CE_CLEAR_SRC: u32 = 0x4B;
/// The panel's status: the keylock and the IPL type.
#[cfg(test)]
const CE_PANEL_STATUS: u32 = 0x48;
/// The most a DMA to the service processor is taken to move.
const DMA_MAX: u64 = 0x1000;

/// Return `rc` to the caller through the link register, as the method's `blr` would.
/// The doubleword at real `real`, when it reads.
fn dw(m: &Machine, real: u64) -> Option<u64> {
    m.read_real(real, 8).ok().and_then(|b| <[u8; 8]>::try_from(b.as_slice()).ok()).map(u64::from_be_bytes)
}

/// The words of the instructions a rule matched at a site, read where the site's own
/// instruction executes (`ea`, the site placed at `site`): as many as `span` holds, fewer when
/// one does not translate.
fn matched_words(m: &Machine, ea: u64, site: u64, span: &(u64, Vec<u32>)) -> Vec<u32> {
    let first = ea.wrapping_sub(site.wrapping_sub(span.0));
    (0..span.1.len())
        .map_while(|i| {
            m.read_ea(first.wrapping_add(4 * i as u64), 4)
                .and_then(|b| <[u8; 4]>::try_from(b.as_slice()).ok())
                .map(u32::from_be_bytes)
        })
        .collect()
}

fn return_to_caller(m: &mut Machine, rc: u64) {
    m.write(Register::Gpr(3), rc & M64);
    m.write(Register::Pc, m.read(Register::Lr) & M64);
}

impl Environment {
    /// The patch declared at `ea`, applied.  True when the instruction does not execute.
    pub fn patch(&mut self, m: &mut Machine, ea: u64, sys: &mut dyn Effects) -> bool {
        let steps = sys.steps();
        // a patch declared over a word of the code applies only while that word is there
        if let Some(want) = self.patches.over(ea) {
            let here = m.read_ea(ea, 4).and_then(|b| <[u8; 4]>::try_from(b.as_slice()).ok()).map(u32::from_be_bytes);
            if here != Some(want) {
                sys.say(&format!(
                    "-- patch at EA {:#x} not applied at step {steps}: the word there is {}, the patch was declared over {want:08x}",
                    ea & M64,
                    here.map_or("unreadable".to_string(), |w| format!("{w:08x}"))
                ));
                return false;
            }
        }
        let (applied, first) = self.patches.apply(m, ea);
        if let Some(first) = first {
            sys.say(&format!(
                "-- patch first applied at step {steps}: {} at EA {:#x} -- {}",
                first.action.name(),
                ea & M64,
                first.reason
            ));
        }
        applied
    }

    /// Is the instruction at `ea`, fetched from `real`, the own code of a site whose placed
    /// real `wanted` accepts?  `Some(placed real)` when it is.  A site is found by its effective
    /// address alone; foreign code at one (problem state, or another word in the frame) is
    /// counted, said the first time, and not answered (`None`).
    fn own_site(&mut self, m: &Machine, ea: u64, real: u64, wanted: impl Fn(&Self, u64) -> bool, sys: &mut dyn Effects) -> Option<u64> {
        let i = self.site_code.lookup(ea)?;
        let placed = self.site_code.site(i).real;
        if !wanted(self, placed) {
            return None;
        }
        let msr = m.read(Register::Msr);
        let word = m.read_real(real, 4).ok().and_then(|b| <[u8; 4]>::try_from(b.as_slice()).ok()).map(u32::from_be_bytes);
        if self.site_code.own(i, ea, msr, word) {
            return Some(placed);
        }
        if self.site_code.note_foreign(i, sys.steps(), ea, real, word, msr) {
            let line = self.site_code.foreign_line(i);
            sys.say(&line);
            let event = self.site_code.foreign_event(i);
            sys.event("SITE", &event);
        }
        None
    }

    /// The I/O declarations at their sites: at a crossing at the instruction at `ea`, fetched
    /// from real `real`.
    pub fn declare_io(&mut self, m: &mut Machine, ea: u64, real: u64, sys: &mut dyn Effects) {
        let is_io = |e: &Self, placed: u64| e.io.as_ref().is_some_and(|io| io.sites().contains(&placed));
        let Some(site) = self.own_site(m, ea, real, is_io, sys) else { return };
        if let Some(io) = &mut self.io {
            let mut view = MachineView(m);
            let (presence, vpd) = io.cross(site, &mut view);
            let mut lines = Vec::new();
            for d in presence.into_iter().chain(vpd.ok().flatten()) {
                lines.push(format!(
                    "-- DECLARE: {} at real {:#x}: {}",
                    d.fact.name(),
                    d.site,
                    if d.written {
                        format!("{:#x} into real {:#x}", d.value, d.cell.unwrap_or(0))
                    } else {
                        d.refused.clone().or(d.error.clone()).unwrap_or_else(|| "not written".to_string())
                    }
                ));
            }
            for line in lines {
                sys.say(&line);
            }
        }
    }

    /// The behaviour armed at the site of the instruction at `ea` (fetched from `real`),
    /// answered when it is the site's own code.
    pub fn answer(&mut self, m: &mut Machine, real: u64, ea: u64, sys: &mut dyn Effects) {
        let is_behaviour = |e: &Self, placed: u64| e.behaviours.as_ref().is_some_and(|b| b.role_at(placed).is_some());
        let Some(site) = self.own_site(m, ea, real, is_behaviour, sys) else { return };
        let role = self.behaviours.as_mut().and_then(|e| e.reach(site));
        if let Some(role) = role {
            self.answer_role(m, &role, ea, sys);
        }
    }

    fn answer_role(&mut self, m: &mut Machine, role: &str, ea: u64, sys: &mut dyn Effects) {
        match INTERFACE_SITES.iter().find(|(r, _)| *r == role).map(|(_, call)| *call) {
            Some(InterfaceCall::Send { resident }) => self.sp_send(m, resident, sys),
            Some(InterfaceCall::AckSynchReceive) => self.sp_ack_synch(m, sys),
            Some(InterfaceCall::AckAsynchReceive) => {
                let steps = sys.steps();
                let (rc, _action) = interface::action(m.service_processor_receive_async_ack(steps));
                return_to_caller(m, rc as u64);
            }
            Some(InterfaceCall::DmaToSp) => self.sp_dma(m, sys),
            Some(InterfaceCall::ServiceLogAdd) => {
                if m.read(Register::Gpr(3)) & M64 != 0 {
                    return;
                }
                m.service_processor_skip_null_log();
                m.write(Register::Pc, m.read(Register::Lr) & M64);
            }
            Some(InterfaceCall::AbstractMethod) => self.sp_abstract_method(m, sys),
            None => match role {
                "sp.interface_init" => self.supply_interface_object(m, ea, sys),
                "storage.static_directory_gate" => self.gate_answer(m, ea, sys),
                "storage.heap_simulator_check" => self.hardware_mode_answer(m, ea, sys),
                _ => {}
            },
        }
    }

    /// A message to the service processor (r3 = the 12-byte message, r4 = its flag).
    fn sp_send(&mut self, m: &mut Machine, resident: bool, sys: &mut dyn Effects) {
        let steps = sys.steps();
        let r3 = m.read(Register::Gpr(3)) & M64;
        let flag = (m.read(Register::Gpr(4)) & 0xFFFF_FFFF) as u32;
        let Some(raw) = m.read_ea(r3, 12) else {
            // a message that cannot be read is declined, not guessed at
            self.interface.unreadable += 1;
            if self.interface.unreadable <= 3 {
                sys.say(&format!("-- SERVICE PROCESSOR: message at {r3:#x} does not translate (step {steps}); declined"));
            }
            return_to_caller(m, 1);
            return;
        };
        let word = |at: usize| u32::from_be_bytes([raw[at], raw[at + 1], raw[at + 2], raw[at + 3]]);
        let (typ, w4, w8) = (word(0), word(4), word(8));
        if typ == CE_TOD_READ || typ == CE_TOD_WRITE {
            sys.battery_clock_before(m, typ, w4, w8);
        }
        let (rc, action) = interface::action(if resident {
            m.service_processor_send_resident(typ, w4, w8, steps)
        } else {
            m.service_processor_send(typ, w4, w8, flag, steps)
        });
        if action == "poweroff" {
            sys.power_off(m, typ);
            return;
        }
        if action == "ipl" {
            self.sp_echo(m, typ, w4, w8, &action, sys);
            sys.ipl(m, typ);
            return;
        }
        if typ == CE_SRC_DISPLAY {
            if let Some(p) = m.panel() {
                let n = p.count.max(1).min(p.words.len());
                sys.front_panel_show(steps, &p.words[..n]);
            }
        }
        if typ == CE_CLEAR_SRC && action == "ok" {
            sys.front_panel_clear(steps);
        }
        self.sp_echo(m, typ, w4, w8, &action, sys);
        return_to_caller(m, rc as u64);
    }

    /// The acknowledgement, awaited (r3 = the acknowledgement record).  A time-of-day read's
    /// answer carries its fields at +4, the auxiliary byte the declared one; a panel-status
    /// read's carries the panel's status word at +4.
    fn sp_ack_synch(&mut self, m: &mut Machine, sys: &mut dyn Effects) {
        let steps = sys.steps();
        let r3 = m.read(Register::Gpr(3)) & M64;
        let (rc, fields) = match m.service_processor_receive_ack(steps) {
            AckReply::None => (1, None),
            AckReply::AsConstructed => (0, None),
            AckReply::Fields { w4, w8 } => (0, Some((w4, (w8 & !0x00FF_0000) | ((sys.aux_byte() as u32) << 16)))),
            AckReply::Word { w4 } => (0, Some((w4, 0))),
        };
        if let Some((w4, w8)) = fields {
            let bytes = [w4.to_be_bytes(), w8.to_be_bytes()].concat();
            if !m.write_ea(r3.wrapping_add(4), &bytes) {
                let text = format!(
                    "SERVICE PROCESSOR: the acknowledgement record at {r3:#x} does not translate; the answer has nowhere \
                     to go"
                );
                sys.stop(m, &text);
                return;
            }
        }
        return_to_caller(m, rc as u64);
    }

    /// A DMA into the service processor's storage: (r3 length, r4 buffer, r5 the service
    /// processor's address, r6 flag).  The whole transfer is handed over.
    fn sp_dma(&mut self, m: &mut Machine, sys: &mut dyn Effects) {
        let steps = sys.steps();
        let ln = m.read(Register::Gpr(3)) & 0xFFFF;
        let buf = m.read(Register::Gpr(4)) & M64;
        let sp_addr = m.read(Register::Gpr(5)) & M64;
        let flag = m.read(Register::Gpr(6)) & 0xFFFF_FFFF;
        if ln > DMA_MAX {
            self.interface.unreadable += 1;
            sys.say(&format!(
                "-- SERVICE PROCESSOR: DMA of {ln:#x} bytes from {buf:#x} is longer than any transfer this service \
                 processor takes ({DMA_MAX:#x}; step {steps}); declined"
            ));
            return_to_caller(m, 1);
            return;
        }
        let raw = if ln > 0 { m.read_ea(buf, ln) } else { Some(Vec::new()) };
        let Some(raw) = raw else {
            self.interface.unreadable += 1;
            if self.interface.unreadable <= 3 {
                sys.say(&format!("-- SERVICE PROCESSOR: DMA of {ln:#x} bytes from {buf:#x} does not translate (step {steps}); declined"));
            }
            return_to_caller(m, 1);
            return;
        };
        if self.interface.dma_echoed < self.interface.dma_echo_max {
            self.interface.dma_echoed += 1;
            let shown = &raw[..raw.len().min(0x80)];
            let hex: String = shown.iter().map(|b| format!("{b:02x}")).collect();
            let text = ebcdic::cp037_decode(shown).replace('\0', ".");
            sys.say(&format!("-- SERVICE PROCESSOR: DMA {ln:#x} bytes {buf:#x} -> {sp_addr:#x} flag {flag}  {hex}  |{text}|  step {steps}"));
        }
        let rc = m.service_processor_dma(raw, sp_addr, steps);
        return_to_caller(m, rc as u64);
    }

    /// The trap every abstract method's slot points at was reached: the caller gets 1 back,
    /// and the call is counted and named.
    fn sp_abstract_method(&mut self, m: &mut Machine, sys: &mut dyn Effects) {
        let steps = sys.steps();
        let lr = m.read(Register::Lr) & M64;
        let this = m.read(Register::Gpr(3));
        let who = self.name_code(lr);
        self.interface.abstract_calls.push((steps, who.clone(), this));
        if !self.interface.abstract_seen.contains(&this) {
            self.interface.abstract_seen.push(this);
            sys.say(&format!("-- abstract method called at step {steps}: object {this:#018x}, from {who}"));
        }
        m.service_processor_pure_virtual();
        m.write(Register::Gpr(3), 1);
        m.write(Register::Pc, lr);
    }

    fn sp_echo(&mut self, m: &mut Machine, typ: u32, w4: u32, w8: u32, action: &str, sys: &mut dyn Effects) {
        if self.interface.echoed >= self.interface.echo_max || typ == CE_SRC_DISPLAY {
            return;
        }
        self.interface.echoed += 1;
        let name = Machine::ce_message_name(typ).unwrap_or_else(|| "?".to_string());
        let action = if typ == CE_TOD_READ {
            match m.service_processor_clock() {
                Some(c) => format!("{action} -> {}", interface::clock_text(c)),
                None => format!("{action} -> (no clock declared)"),
            }
        } else {
            action.to_string()
        };
        let from = self.name_code(m.read(Register::Lr) & M64);
        let steps = sys.steps();
        sys.say(&format!("-- SERVICE PROCESSOR: message {name}({typ:#x}) {w4:08X} {w8:08X}  {action}  from {from}  step {steps}"));
        if self.interface.echoed == self.interface.echo_max {
            sys.say("-- SERVICE PROCESSOR: (further messages counted, not echoed)");
        }
    }

    /// Give the interface object the abstract base's table and step past the constructor call.
    fn supply_interface_object(&mut self, m: &mut Machine, address: u64, sys: &mut dyn Effects) {
        let steps = sys.steps();
        let r3 = m.read(Register::Gpr(3));
        let obj = m.translate(r3, false);
        let (Some(slot), Some((s1, s2))) = (self.interface_object.object_slot, self.interface_object.table_slots) else {
            sys.stop(m, "SERVICE PROCESSOR: the interface object's slots were never derived");
            return;
        };
        let (Some(want), Some(v1), Some(v2)) = (dw(m, slot), dw(m, s1), dw(m, s2)) else {
            sys.stop(m, "SERVICE PROCESSOR: the interface object's slots do not read (unreadable)");
            return;
        };
        let Some(obj) = obj else {
            let text = format!("SERVICE PROCESSOR: the interface object {r3:#x} does not translate");
            sys.stop(m, &text);
            return;
        };
        let table = match self.interface_object.table {
            Some(table) if self.interface_object.supplied > 0 => table,
            _ => {
                let tables = behaviours::abstract_tables(&|ea| m.translate(ea, false), &|r, n| m.read_real(r, n).ok(), v1, v2);
                let want_real = m.translate(want, false);
                if Some(obj) != want_real || tables.len() != 1 {
                    let shown: Vec<String> = tables.iter().map(|t| format!("{t:#x}")).collect();
                    let text = format!(
                        "SERVICE PROCESSOR: the interface object {obj:#x} (expected {want:#x}) or the abstract base's table \
                         is not found between the concrete tables {v1:#x}/{v2:#x} (candidates [{}])",
                        shown.join(", ")
                    );
                    sys.stop(m, &text);
                    return;
                }
                let table = tables[0];
                self.interface_object.first = Some(steps);
                self.interface_object.table = Some(table);
                self.interface_object.object = Some(obj);
                sys.say(&format!(
                    "-- SERVICE PROCESSOR: the interface object {obj:#x} takes the abstract method table {table:#x} ({} identical slots)",
                    behaviours::INTERFACE_SLOTS
                ));
                table
            }
        };
        let _ = m.write_real(obj, &table.to_be_bytes(), None);
        self.interface_object.supplied += 1;
        m.write(Register::Pc, address.wrapping_add(4));
    }

    /// The static directory's microcode-section gate: on a D-mode IPL, 1 in the register the
    /// test reads.
    fn gate_answer(&mut self, m: &mut Machine, ea: u64, sys: &mut dyn Effects) {
        let Some(mut gate) = self.gate.take() else { return };
        self.gate_answer_at(m, &mut gate, ea, sys);
        self.gate = Some(gate);
    }

    fn gate_answer_at(&mut self, m: &mut Machine, gate: &mut StaticDirectoryGate, ea: u64, sys: &mut dyn Effects) {
        let steps = sys.steps();
        let at = gate.site;
        let env = (m.read(Register::Gpr(gate.register as u8)) & 0xFF) as u8;
        let (words, want) = (matched_words(m, ea, at, &gate.span), &gate.span.1);
        let fixed = m.translate(m.read(Register::Gpr(gate.pointer_register as u8)), false);
        if words != *want || fixed != Some(gate.fixed_area) {
            let shown: Vec<String> = words.iter().map(|w| format!("{w:#x}")).collect();
            let text = format!(
                "SERVICE: the static-directory gate at {at:#x} is not the one derived from the placed image (words [{}], \
                 pointer -> {})",
                shown.join(", "),
                fixed.map_or("None".to_string(), |f| format!("{f:#x}"))
            );
            sys.stop(m, &text);
            return;
        }
        let r2 = m.read(Register::Gpr(2));
        let chain = behaviours::ipl_type_chain(&mut MachineView(m), r2, gate.toc_slot, gate.type_byte);
        let read_byte = |real: u64| m.read_real(real, 1).ok().and_then(|b| b.first().copied());
        let declared = self.placement.ipl.parameters_at.and_then(|hv| read_byte(hv + gate.type_byte)).map(|b| b & 3);
        let ipl = match chain.ipl {
            None => {
                if gate.present && env == 0 {
                    let text = format!(
                        "SERVICE: at the static-directory gate the system's IPL type does not follow from table-of-contents \
                         slot {} (the {} does not translate); the gate cannot be answered",
                        signed_hex(gate.toc_slot),
                        chain.broken()
                    );
                    sys.stop(m, &text);
                    return;
                }
                declared
            }
            Some(ipl) => {
                if let Some(d) = declared {
                    if ipl != d && (ipl == 3) != (d == 3) && gate.present && env == 0 {
                        let text = format!(
                            "SERVICE: at the static-directory gate the system reads IPL type {ipl} and the machine declared \
                             {d}; exactly one says D, so the gate cannot be answered"
                        );
                        sys.stop(m, &text);
                        return;
                    }
                }
                Some(ipl)
            }
        };
        let did = if !gate.present {
            "nothing (the gate is not answered on this machine)".to_string()
        } else if env != 0 {
            "nothing (the byte is already non-zero)".to_string()
        } else if ipl != Some(3) {
            format!("nothing (IPL type {}, not D)", ipl.map_or("None".to_string(), |i| i.to_string()))
        } else {
            m.write(Register::Gpr(gate.register as u8), 1);
            gate.presented += 1;
            "presented 1: the microcode section is built empty".to_string()
        };
        gate.visits.push(behaviours::GateVisit { step: steps, env, ipl, did: did.clone() });
        let line = format!(
            "-- static-directory gate at {at:#x}: environment byte {env:#04x}, IPL type {} -> {did}  step {steps}",
            ipl.map_or("None".to_string(), |i| i.to_string())
        );
        sys.say(&line);
    }

    /// A test of the environment mode answered as the hardware mode answers it: the register
    /// the test reads is given the value derived with the site, and the test runs on.
    fn hardware_mode_answer(&mut self, m: &mut Machine, ea: u64, sys: &mut dyn Effects) {
        let Some(check) = self.heap_check.as_mut() else { return };
        let steps = sys.steps();
        let (words, want) = (matched_words(m, ea, check.site, &check.span), &check.span.1);
        if words != *want {
            let shown: Vec<String> = words.iter().map(|w| format!("{w:#x}")).collect();
            let text = format!(
                "SERVICE: the {} at {:#x} is not the one derived from the placed image (words [{}])",
                check.title,
                check.site,
                shown.join(", ")
            );
            sys.stop(m, &text);
            return;
        }
        let reg = Register::Gpr(check.register as u8);
        let was = m.read(reg) & M64;
        m.write(reg, check.value);
        check.presented += 1;
        if check.presented <= 3 {
            let line = format!(
                "-- {} at {:#x}: r{} {was:#x} -> {:#x} (the hardware mode's answer)  step {steps}",
                check.title, check.site, check.register, check.value
            );
            sys.say(&line);
        }
    }

    /// The image's log record (the reserved-opcode request): counted, the first few read into
    /// the trace as text.
    pub fn log_record(&mut self, m: &mut Machine, sys: &mut dyn Effects) {
        self.log_records += 1;
        if self.log_records > 4 {
            return;
        }
        let buf = m.read(Register::Gpr(3));
        let ln = m.read(Register::Gpr(4)) & 0xFFFF_FFFF;
        let raw = if ln > 0 && ln <= 0x4000 { m.read_ea(buf, ln) } else { None };
        let Some(raw) = raw else {
            sys.say(&format!("-- LOG record at {buf:#x} ({ln:#x} bytes) does not translate"));
            return;
        };
        let text = ebcdic::cp037_decode(&raw).replace('\0', " ");
        let shown: String = text.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(300).collect();
        let (n, steps) = (self.log_records, sys.steps());
        sys.say(&format!("-- LOG record {n} ({} bytes) at step {steps}: {shown}", raw.len()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::behaviours::{EnvironmentBehaviours, BEHAVIOURS};
    use crate::sites::{Site, Sites, MSR_PR};
    use solstice_machine::error::MachineResult;
    use solstice_machine_ppcas::machine::Callouts;

    /// Where the image placed the routine; the frame the system paged it into later, which is
    /// also (in real mode) the effective address it executes under here; the caller's return.
    const PLACED: u64 = 0x2000;
    const MOVED: u64 = 0x3000;
    const CALLER: u64 = 0x5000;
    /// The routine's first word as placed (`ld r6,0x10(r3)`); another program's (`addi r5,r5,1`).
    const ROUTINE: u32 = 0xE8C3_0010;
    const FOREIGN: u32 = 0x38A5_0001;
    const NOP: u32 = 0x6000_0000;

    #[derive(Default)]
    struct Said {
        lines: Vec<String>,
        events: Vec<(String, String)>,
        steps: u64,
        /// The stops, when a test expects them (otherwise a stop fails the test).
        stops: Option<Vec<String>>,
    }

    impl Effects for Said {
        fn say(&mut self, line: &str) {
            self.lines.push(line.to_string());
        }
        fn event(&mut self, kind: &str, text: &str) {
            self.events.push((kind.to_string(), text.to_string()));
        }
        fn steps(&self) -> u64 {
            self.steps
        }
        fn stop(&mut self, _m: &mut Machine, text: &str) {
            match &mut self.stops {
                Some(stops) => stops.push(text.to_string()),
                None => panic!("no stop is expected: {text}"),
            }
        }
        fn front_panel_show(&mut self, _step: u64, _words: &[u32]) {}
        fn front_panel_clear(&mut self, _step: u64) {}
        fn aux_byte(&self) -> u8 {
            0
        }
        fn battery_clock_before(&mut self, _m: &mut Machine, _typ: u32, _w4: u32, _w8: u32) {}
        fn power_off(&mut self, _m: &mut Machine, _typ: u32) {}
        fn ipl(&mut self, _m: &mut Machine, _typ: u32) {}
    }

    /// The system's half: at a callout at one of a site's effective addresses the environment
    /// answers, as the system's `armed` does.  Every callout is kept, by (EA, real).
    struct Sys {
        env: Environment,
        said: Said,
        callouts: Vec<(u64, u64)>,
    }

    impl Sys {
        fn new() -> Sys {
            Sys { env: environment(), said: Said::default(), callouts: Vec::new() }
        }
    }

    impl Callouts<solstice_machine_ppcas::Cpu, solstice_machine_ppcas::PowerPcAs> for Sys {
        fn callout(&mut self, m: &mut Machine, ea: u64, real: u64, _reason: &str, retired: u64) -> MachineResult<()> {
            self.said.steps = retired;
            self.callouts.push((ea, real));
            if self.env.site_code.is_site_ea(ea) {
                self.env.answer(m, real, ea, &mut self.said);
            }
            Ok(())
        }
        fn work(&mut self, _m: &mut Machine, _mask: u32, _ea: u64, _real: u64, _redirected: bool) -> MachineResult<()> {
            Ok(())
        }
    }

    /// The environment with the service-tools log accommodation's site placed at `PLACED`
    /// (every other behaviour's site out of the way), its instruction executing at `MOVED`: the
    /// one effective address it is armed at.
    fn environment() -> Environment {
        let mut sites = Vec::new();
        for (i, role) in BEHAVIOURS.iter().filter(|b| !b.by_processor).flat_map(|b| b.roles.iter()).enumerate() {
            let real = if *role == "sp.service_log_add" { PLACED } else { 0x8_0000 + 4 * i as u64 };
            sites.push((role.to_string(), real));
        }
        let mut b = EnvironmentBehaviours::new(0);
        b.arm(&sites, &[]).unwrap();
        let mut env = Environment::default();
        env.behaviours = Some(b);
        env.site_code = Sites::new(vec![Site { role: "sp.service_log_add".into(), real: PLACED, forms: vec![MOVED], word: ROUTINE }]);
        env
    }

    fn machine(at: u64, words: &[u32], msr: u64) -> Machine {
        let mut m = Machine::new(1 << 20);
        let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_be_bytes()).collect();
        m.write_real(at, &bytes, None).unwrap();
        m.write_real(CALLER, &[NOP, NOP, NOP, NOP].iter().flat_map(|w| w.to_be_bytes()).collect::<Vec<u8>>(), None).unwrap();
        for ea in env_eas() {
            m.hot_ea_add(ea);
        }
        m.write(Register::Msr, msr);
        m.write(Register::Gpr(3), 0);
        m.write(Register::Lr, CALLER);
        m.write(Register::Pc, at);
        m
    }

    /// The effective addresses the system arms for the environment's sites, as it does at
    /// install.
    fn env_eas() -> Vec<u64> {
        environment().site_eas()
    }

    /// Another program, in problem state, at its own effective address, executes in the frame
    /// the routine was placed in: the processor does not even call out (nothing is armed at the
    /// placed real), so it runs on, unanswered and uncounted.
    #[test]
    fn foreign_code_at_a_sites_placed_real_is_not_called_out() {
        assert_eq!(env_eas(), vec![MOVED], "the site is armed at its effective address alone");
        let mut m = machine(PLACED - 8, &[NOP, NOP, FOREIGN, NOP, NOP, FOREIGN, NOP], MSR_PR);
        let mut sys = Sys::new();
        m.run(PLACED - 8, 6, &mut sys).unwrap();
        assert_eq!(m.read(Register::Pc), PLACED + 16, "the program ran on past the site");
        assert_eq!(m.read(Register::Gpr(5)), 2, "the program's own instruction at the site executed, and its next");
        assert!(sys.callouts.is_empty(), "no callout: {:x?}", sys.callouts);
        assert_eq!(m.callout_why().total(), 0);
        let b = sys.env.behaviours.as_ref().unwrap();
        assert_eq!(b.reached.get("service-log").copied().unwrap_or(0), 0, "never answered");
        assert_eq!(sys.env.site_code.foreign_total(), 0);
        assert!(sys.said.lines.is_empty() && sys.said.events.is_empty());
    }

    /// The routine itself, paged into another frame, is answered at its own effective address:
    /// the append to the absent log returns to the caller.
    #[test]
    fn the_sites_own_code_is_answered_in_whatever_frame_holds_it() {
        let mut m = machine(MOVED, &[ROUTINE, NOP, NOP], 0);
        let mut sys = Sys::new();
        m.run(MOVED, 2, &mut sys).unwrap();
        assert_eq!(m.read(Register::Pc), CALLER + 4, "returned to the caller, then ran on");
        assert_eq!(sys.env.behaviours.as_ref().unwrap().reached.get("service-log").copied(), Some(1));
        assert_eq!(sys.env.site_code.foreign_total(), 0);
        assert!(sys.said.lines.is_empty() && sys.said.events.is_empty());
    }

    // ---- the service processor's interface: the panel's status ----------------------------

    /// Where the message is, and where the acknowledgement record is.
    const MESSAGE: u64 = 0x1000;
    const ACK: u64 = 0x2000;

    /// The system's side for the service processor's messages: its auxiliary byte.
    #[derive(Default)]
    struct Aux(u8);

    impl Effects for Aux {
        fn say(&mut self, _line: &str) {}
        fn event(&mut self, _kind: &str, _text: &str) {}
        fn steps(&self) -> u64 {
            1
        }
        fn stop(&mut self, _m: &mut Machine, text: &str) {
            panic!("no stop is expected: {text}");
        }
        fn front_panel_show(&mut self, _step: u64, _words: &[u32]) {}
        fn front_panel_clear(&mut self, _step: u64) {}
        fn aux_byte(&self) -> u8 {
            self.0
        }
        fn battery_clock_before(&mut self, _m: &mut Machine, _typ: u32, _w4: u32, _w8: u32) {}
        fn power_off(&mut self, _m: &mut Machine, _typ: u32) {}
        fn ipl(&mut self, _m: &mut Machine, _typ: u32) {}
    }

    /// A machine with a service processor (its battery clock declared) whose control panel
    /// stands at `keylock` and `ipl_type`, and an environment.
    fn sp_machine(keylock: Option<u64>, ipl_type: Option<u64>) -> (Machine, Environment) {
        let mut m = machine(CALLER, &[], 0);
        m.declare_service_processor(Some(solstice_sp::ClockFields { year: 2026, month: 9, day: 27, hour: 16, minute: 3, second: 7 }));
        assert!(m.declare_service_processor_panel(keylock.map(|k| k as u8), ipl_type.map(|t| t as u8)));
        (m, Environment::default())
    }

    /// The guest sends message `typ`: the return code it gets.
    fn send(m: &mut Machine, env: &mut Environment, sys: &mut Aux, typ: u32) -> u64 {
        m.write_real(MESSAGE, &[typ.to_be_bytes(), [0; 4], [0; 4]].concat(), None).unwrap();
        m.write(Register::Gpr(3), MESSAGE);
        m.write(Register::Gpr(4), 0);
        env.sp_send(m, false, sys);
        m.read(Register::Gpr(3))
    }

    /// The guest awaits the acknowledgement: the return code it gets, and the words at +4 and
    /// +8 of its record (zeroed before).
    fn ack(m: &mut Machine, env: &mut Environment, sys: &mut Aux) -> (u64, u32, u32) {
        m.write_real(ACK, &[0; 12], None).unwrap();
        m.write(Register::Gpr(3), ACK);
        env.sp_ack_synch(m, sys);
        let b = m.read_real(ACK, 12).unwrap();
        let word = |at: usize| u32::from_be_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]]);
        (m.read(Register::Gpr(3)), word(4), word(8))
    }

    /// Every keylock position and every IPL type: the read is answered with the panel's word at
    /// +4, and the auxiliary byte is not written into its acknowledgement.
    #[test]
    fn a_panel_status_read_is_answered_with_this_ipls_keylock_and_ipl_type() {
        for keylock in [0x1u64, 0x2, 0x4, 0x8] {
            for ipl_type in 0..4u64 {
                let (mut m, mut env) = sp_machine(Some(keylock), Some(ipl_type));
                let mut sys = Aux(0x5A);
                assert_eq!(send(&mut m, &mut env, &mut sys, CE_PANEL_STATUS), 0);
                assert_eq!(m.read(Register::Pc), CALLER, "returned to the caller");
                let word = 0x0200_0800 | (keylock as u32) << 16 | (ipl_type as u32) << 8;
                assert_eq!(ack(&mut m, &mut env, &mut sys), (0, word, 0), "keylock {keylock:#x}, IPL type {ipl_type}");
            }
        }
    }

    /// With the keylock or the IPL type undeclared the read declines by name, and no
    /// acknowledgement is owed.
    #[test]
    fn a_panel_status_read_with_the_keylock_or_the_ipl_type_undeclared_declines() {
        for (keylock, ipl_type) in [(None, Some(3)), (Some(0x2), None), (None, None)] {
            let (mut m, mut env) = sp_machine(keylock, ipl_type);
            let mut sys = Aux::default();
            assert_eq!(send(&mut m, &mut env, &mut sys, CE_PANEL_STATUS), 1, "{keylock:?} {ipl_type:?}");
            assert_eq!(ack(&mut m, &mut env, &mut sys), (1, 0, 0));
            assert_eq!(m.service_processor_counters().unwrap().by_type[&CE_PANEL_STATUS].declined, 1);
        }
    }

    /// The operator turns the key and selects a type while the system runs: its next read
    /// says so.
    #[test]
    fn a_panel_status_read_follows_the_keylock_and_the_type_selected() {
        let (mut m, mut env) = sp_machine(Some(0x4), Some(0));
        let mut sys = Aux::default();
        assert_eq!(send(&mut m, &mut env, &mut sys, CE_PANEL_STATUS), 0);
        assert_eq!(ack(&mut m, &mut env, &mut sys), (0, 0x0204_0800, 0));
        m.set_service_processor_keylock(0x2);
        m.select_service_processor_ipl_type(1);
        assert_eq!(send(&mut m, &mut env, &mut sys, CE_PANEL_STATUS), 0);
        assert_eq!(ack(&mut m, &mut env, &mut sys), (0, 0x0202_0900, 0));
        assert_eq!((m.service_processor_keylock(), m.service_processor_ipl_type()), (Some(0x2), Some(1)));
    }

    /// A time-of-day read's acknowledgement carries the auxiliary byte in +8's second byte.
    #[test]
    fn the_auxiliary_byte_is_written_into_a_time_of_day_reads_acknowledgement() {
        let (mut m, mut env) = sp_machine(Some(0x2), Some(3));
        let mut sys = Aux(0x5A);
        assert_eq!(send(&mut m, &mut env, &mut sys, CE_TOD_READ), 0);
        assert_eq!(ack(&mut m, &mut env, &mut sys), (0, 0x2026_0703, 0x165A_2709));
    }

    /// With no service processor declared the panel is refused, and the read declines.
    #[test]
    fn the_panel_is_refused_before_the_service_processor_is_declared() {
        let mut m = machine(CALLER, &[], 0);
        assert!(!m.declare_service_processor_panel(Some(0x2), Some(3)));
        assert_eq!(send(&mut m, &mut Environment::default(), &mut Aux::default(), CE_PANEL_STATUS), 1);
    }

    /// Its own address and word, in problem state: still not its own code.  It is called out,
    /// not answered, counted, and said once (a trace line and a `SITE` event).
    #[test]
    fn the_sites_word_at_its_address_in_problem_state_is_not_answered() {
        let mut m = machine(MOVED, &[ROUTINE, NOP, NOP], MSR_PR);
        let mut sys = Sys::new();
        m.run(MOVED, 2, &mut sys).unwrap();
        assert_eq!(m.read(Register::Pc), MOVED + 8);
        assert_eq!(sys.callouts, vec![(MOVED, MOVED)]);
        assert_eq!(sys.env.behaviours.as_ref().unwrap().reached.get("service-log").copied().unwrap_or(0), 0, "never answered");
        assert_eq!(sys.env.site_code.foreign(0).hits, 1);
        assert_eq!(sys.said.lines.len(), 1, "{:?}", sys.said.lines);
        assert!(sys.said.lines[0].starts_with("-- FOREIGN CODE at the site sp.service_log_add: its EA 0x3000"), "{}", sys.said.lines[0]);
        assert!(sys.said.lines[0].contains("in problem state, word e8c30010 where the image placed e8c30010"), "{}", sys.said.lines[0]);
        assert_eq!(sys.said.events.len(), 1, "one event, the first time");
        assert_eq!(sys.said.events[0].0, "SITE");
        assert!(sys.said.events[0].1.starts_with("FOREIGN CODE at the site sp.service_log_add"), "{}", sys.said.events[0].1);
    }

    // ---- the answers that take a derived site ------------------------------------------------

    const LBZ: u32 = (34 << 26) | (28 << 21) | (24 << 16) | 0x78; // lbz r28,0x78(r24)
    const CMPDI: u32 = (11 << 26) | (1 << 21) | (28 << 16); // cmpdi r28,0

    fn put_dw(m: &mut Machine, at: u64, v: u64) {
        m.write_real(at, &v.to_be_bytes(), None).unwrap();
    }

    /// A machine with the gate's words at 0x2000, the fixed area in r24, the chain the system
    /// follows from its table of contents (r2 0x3000, slot +0x40) to its IPL parameters, and the
    /// machine's own IPL parameter block at 0x6000.
    fn gate(system: u8, declared: u8, chain: bool) -> (Machine, Environment, Said) {
        let mut m = Machine::new(1 << 20);
        m.write_real(0x2000, &[LBZ.to_be_bytes(), CMPDI.to_be_bytes()].concat(), None).unwrap();
        put_dw(&mut m, 0x3040, if chain { 0x4000 } else { 0xDEAD_0000_0000 });
        put_dw(&mut m, 0x4000, 0x5000);
        m.write_real(0x5016, &[system], None).unwrap();
        m.write_real(0x6016, &[declared], None).unwrap();
        m.write(Register::Gpr(2), 0x3000);
        m.write(Register::Gpr(24), 0x10000);
        m.write(Register::Gpr(28), 0);
        let mut env = Environment::default();
        env.placement.ipl.parameters_at = Some(0x6000);
        let site = solstice_media::site_rules::Site {
            role: "storage.static_directory_gate".into(),
            real: 0x2004,
            rule: "mode_gate",
            register: Some(28),
            pointer_register: Some(24),
            toc_slot: Some(0x40),
            span: (0x2000, vec![LBZ, CMPDI]),
            ..Default::default()
        };
        env.gate = Some(StaticDirectoryGate::new(&site, 0x16, 0x10000).unwrap());
        (m, env, Said { stops: Some(Vec::new()), steps: 9, ..Said::default() })
    }

    #[test]
    fn the_gate_presents_the_hardware_answer_on_a_d_ipl() {
        let (mut m, mut env, mut said) = gate(3, 3, true);
        env.gate_answer(&mut m, 0x2004, &mut said);
        assert_eq!(said.stops, Some(vec![]));
        assert_eq!(m.read(Register::Gpr(28)), 1);
        assert_eq!(env.gate.as_ref().unwrap().presented, 1);
        assert!(said.lines[0].contains("IPL type 3 -> presented 1"), "{:?}", said.lines);
    }

    #[test]
    fn the_gate_answers_nothing_on_an_a_ipl() {
        let (mut m, mut env, mut said) = gate(0, 0, true);
        env.gate_answer(&mut m, 0x2004, &mut said);
        assert_eq!((said.stops, m.read(Register::Gpr(28))), (Some(vec![]), 0));
        assert!(said.lines[0].contains("not D"), "{:?}", said.lines);
    }

    #[test]
    fn the_gate_stops_when_the_systems_chain_does_not_follow() {
        let (mut m, mut env, mut said) = gate(3, 3, false);
        env.gate_answer(&mut m, 0x2004, &mut said);
        let stops = said.stops.unwrap();
        assert_eq!(stops.len(), 1);
        assert!(stops[0].contains("does not follow from table-of-contents slot 0x40") && stops[0].contains("global pointer"), "{}", stops[0]);
        assert_eq!(m.read(Register::Gpr(28)), 0);
    }

    #[test]
    fn the_gate_stops_on_an_a_ipl_too_when_the_systems_chain_does_not_follow() {
        // the stop is the derivation's self-check, not the D IPL's answer: it holds for every type
        let (mut m, mut env, mut said) = gate(0, 0, false);
        env.gate_answer(&mut m, 0x2004, &mut said);
        let stops = said.stops.unwrap();
        assert!(stops.len() == 1 && stops[0].contains("does not follow from table-of-contents slot 0x40"), "{stops:?}");
        assert_eq!(m.read(Register::Gpr(28)), 0);
    }

    #[test]
    fn the_gate_stops_when_its_instructions_are_not_the_derived_ones_or_its_pointer_is_not_the_fixed_area() {
        let (mut m, mut env, mut said) = gate(3, 3, true);
        m.write_real(0x2000, &NOP.to_be_bytes(), None).unwrap();
        env.gate_answer(&mut m, 0x2004, &mut said);
        let stops = said.stops.take().unwrap();
        assert!(stops.len() == 1 && stops[0].contains("not the one derived from the placed image"), "{stops:?}");
        let (mut m, mut env, mut said) = gate(3, 3, true);
        m.write(Register::Gpr(24), 0x20000);
        env.gate_answer(&mut m, 0x2004, &mut said);
        let stops = said.stops.take().unwrap();
        assert!(stops.len() == 1 && stops[0].contains("pointer -> 0x20000"), "{stops:?}");
    }

    #[test]
    fn the_gate_stops_when_exactly_one_side_says_d() {
        let (mut m, mut env, mut said) = gate(0, 3, true);
        env.gate_answer(&mut m, 0x2004, &mut said);
        let stops = said.stops.unwrap();
        assert!(stops.len() == 1 && stops[0].contains("exactly one says D"), "{stops:?}");
    }

    const BNE: u32 = (16 << 26) | (4 << 21) | (2 << 16) | 0x40;
    const CHECK: [u32; 3] = [(34 << 26) | (29 << 21) | (31 << 16) | 0x78, (11 << 26) | (1 << 21) | (29 << 16), BNE];

    fn heap_check() -> (Machine, Environment, Said) {
        let mut m = Machine::new(1 << 20);
        m.write_real(0x2000, &CHECK.iter().flat_map(|w| w.to_be_bytes()).collect::<Vec<u8>>(), None).unwrap();
        m.write(Register::Gpr(29), 0);
        let site = solstice_media::site_rules::Site {
            role: "storage.heap_simulator_check".into(),
            real: 0x2004,
            rule: "simulator_mode_check",
            register: Some(29),
            pointer_register: Some(31),
            value: Some(1),
            span: (0x2000, CHECK.to_vec()),
            ..Default::default()
        };
        let mut env = Environment::default();
        env.heap_check = Some(behaviours::HardwareModeAnswer::new(&site, "simulator-mode heap check").unwrap());
        (m, env, Said { stops: Some(Vec::new()), steps: 5, ..Said::default() })
    }

    #[test]
    fn the_mode_test_is_given_the_hardware_value_and_runs_on() {
        let (mut m, mut env, mut said) = heap_check();
        env.hardware_mode_answer(&mut m, 0x2004, &mut said);
        assert_eq!((said.stops, m.read(Register::Gpr(29))), (Some(vec![]), 1));
        assert_eq!(env.heap_check.as_ref().unwrap().presented, 1);
        assert!(said.lines[0].contains("r29 0x0 -> 0x1 (the hardware mode's answer)"), "{:?}", said.lines);
    }

    #[test]
    fn the_mode_test_stops_when_its_instructions_are_not_the_derived_ones() {
        let (mut m, mut env, mut said) = heap_check();
        m.write_real(0x2008, &NOP.to_be_bytes(), None).unwrap();
        env.hardware_mode_answer(&mut m, 0x2004, &mut said);
        let stops = said.stops.unwrap();
        assert!(stops.len() == 1 && stops[0].contains("not the one derived from the placed image"), "{stops:?}");
        assert_eq!(m.read(Register::Gpr(29)), 0);
    }

    /// An interface object whose slots (at 0x200) name the object at `obj` and the two concrete
    /// tables; a concrete table at 0x10000 and at 0x10200, the abstract base's between them.
    fn interface(obj: u64, abstract_at: &[u64]) -> (Machine, Environment, Said) {
        let mut m = Machine::new(1 << 20);
        for (at, first) in [(0x10000u64, 0x1000u64), (0x10200, 0x2000)] {
            put_dw(&mut m, at, 0);
            for i in 0..behaviours::INTERFACE_SLOTS as u64 {
                put_dw(&mut m, at + 8 * (i + 1), first + 0x100 * i);
            }
        }
        for at in abstract_at {
            put_dw(&mut m, *at, 0);
            for i in 0..behaviours::INTERFACE_SLOTS as u64 {
                put_dw(&mut m, at + 8 * (i + 1), 0xFFFF_FFFF_8043_9F20);
            }
        }
        put_dw(&mut m, 0x200, obj);
        put_dw(&mut m, 0x208, 0x10000);
        put_dw(&mut m, 0x210, 0x10200);
        m.write(Register::Gpr(3), obj);
        let mut env = Environment::default();
        env.interface_object.object_slot = Some(0x200);
        env.interface_object.table_slots = Some((0x208, 0x210));
        (m, env, Said { stops: Some(Vec::new()), steps: 7, ..Said::default() })
    }

    #[test]
    fn the_interface_object_takes_the_one_abstract_table() {
        let (mut m, mut env, mut said) = interface(0x100, &[0x10050]);
        env.supply_interface_object(&mut m, 0x4000, &mut said);
        assert_eq!(said.stops, Some(vec![]));
        assert_eq!(dw(&m, 0x100), Some(0x10050));
        assert_eq!(m.read(Register::Pc), 0x4004);
        assert_eq!((env.interface_object.table, env.interface_object.supplied), (Some(0x10050), 1));
        // the next construction takes the same table
        put_dw(&mut m, 0x100, 0);
        env.supply_interface_object(&mut m, 0x4000, &mut said);
        assert_eq!((dw(&m, 0x100), env.interface_object.supplied), (Some(0x10050), 2));
    }

    #[test]
    fn the_interface_object_stops_the_run_when_the_abstract_table_is_not_one_or_the_object_is_not_the_global() {
        let (mut m, mut env, mut said) = interface(0x100, &[0x10030, 0x10080]);
        env.supply_interface_object(&mut m, 0x4000, &mut said);
        let stops = said.stops.take().unwrap();
        assert!(stops.len() == 1 && stops[0].contains("not found between the concrete tables"), "{stops:?}");
        assert_eq!(dw(&m, 0x100), Some(0), "nothing installed");
        let (mut m, mut env, mut said) = interface(0x100, &[0x10050]);
        m.write(Register::Gpr(3), 0x180);
        env.supply_interface_object(&mut m, 0x4000, &mut said);
        let stops = said.stops.take().unwrap();
        assert!(stops.len() == 1 && stops[0].contains("the interface object 0x180 (expected 0x100)"), "{stops:?}");
    }
}
