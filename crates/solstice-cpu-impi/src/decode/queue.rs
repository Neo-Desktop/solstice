//! Queues and dispatching: the task dispatcher's enable, disable and re-dispatch, the TDE
//! queue instructions, the send/receive counters, the send/receive queues and their messages,
//! SC21-9037-03 ch. 5 and ch. 10, and the AS/400 forms that read or set a task's TDE.

use super::types::{Imm4, Imm8, Reg, Storage};
use super::{Insn, Name, Status};

/// A decoded queueing or dispatching instruction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Queue {
    /// `0D x0` ETD: enable the task dispatcher (the task interval timer runs again), dispatch.
    Etd,
    /// `0D x1` DTD: disable the task dispatcher (the task interval timer stops).
    Dtd,
    /// `0D x2` RMCM: reset machine check mode (the machine check log buffer can take the next
    /// log).
    Rmcm,
    /// `0D x4` TI: terminate immediately, the code in R(code).
    Ti { code: Reg },
    /// `0D x9`: B(tde) <- the current TDE, by the address it was enqueued with (meaning from its use).
    CurrentTde { tde: Reg },
    /// `0D xA`: a no-op (unnamed extender).
    MonitoredTdeNoop,
    /// `55`: B(byte) <- the byte of the bit map at `map` holding bit R(bit); R(bit) <- the bit's
    /// mask (unnamed opcode, meaning from its use).
    BitAddress { byte: Reg, bit: Reg, map: Storage },
    /// `66` SENDC: send count to the SRC at `counter`; `options` bit 01 = preempt.
    Sendc { options: Imm8, counter: Storage },
    /// `67` RECC: receive count from the SRC at `counter` (wait when it is short); `options`
    /// bit 20 on the AS/400 takes a lock.
    Recc { options: Imm8, counter: Storage },
    /// `68` SENDM: send the SRM B(msg) addresses to the SRQ at `queue`; `options` bit 01 =
    /// preempt.
    Sendm { msg: Reg, options: Imm4, queue: Storage },
    /// `69` SENDMW: SENDM, then the current task waits until the SRM is done with: its TDE
    /// leaves the prime TDQ; `search` the search type (bit 15 not used).
    Sendmw { msg: Reg, search: Imm4, queue: Storage },
    /// `6C` EQM: enqueue the SRM B(msg) addresses on the SRQ at `queue` (no waiter woken).
    Eqm { msg: Reg, options: Imm4, queue: Storage },
    /// `6D e0` EQTDE: enqueue the TDE B(tde) addresses on the TDE queue at `queue`.
    Eqtde { tde: Reg, queue: Storage },
    /// `6D e1` DQTDE: dequeue the TDE B(tde) addresses from the TDE queue at `queue`.
    Dqtde { tde: Reg, queue: Storage },
    /// `6D e6` DTDQ: re-latch the mode bits and invoke the dispatcher (the operand unused).
    Dtdq { op: Storage },
    /// `6D e8`: a counted no-op (unnamed extender; the operand unused).
    Form6d8 { op: Storage },
    /// `6D eE`: exchange W(priority) with the priority word of the TDE at `tde` (unnamed
    /// extender, meaning from its use).
    ExchangePriority { priority: Reg, tde: Storage },
    /// `D9` RECM: receive a message from the SRQ at `queue` into B(msg) (wait when there is
    /// none), `search` the search type, `key` the key compared.
    Recm { msg: Reg, search: Imm4, queue: Storage, key: Storage },
    /// `DA` DQM: RECM that never waits (CC 3 when no message matches).
    Dqm { msg: Reg, search: Imm4, queue: Storage, key: Storage },
    /// `79 eE` STTDH: the current task's state halfword (TDE +0x92) <- R(source), or, for an
    /// operand whose low byte is zero, a test of it (`TaskState::sttdh`; meaning from the
    /// microcode and the licensed internal code's use).
    Sttdh { source: Reg },
    /// `B6`: dequeue from the SRQ at `queue` the SRM whose key matches the key described at
    /// `arg` into B(msg), `search` DQM's search type (unnamed opcode, meaning from its use).
    DequeueByKey { msg: Reg, search: Imm4, queue: Storage, arg: Storage },
    /// `B3`: B6 without the dequeue: B(msg) <- the SRM found (unnamed opcode, meaning from its use).
    FindByKey { msg: Reg, search: Imm4, queue: Storage, arg: Storage },
    /// `BE rF` DQMKM: dequeue from the SRQ at `queue` into B(msg) the first SRM whose 8-byte
    /// key matches the key and mask at `arg` (never waits; CC 3 when none matches).
    Dqmkm { msg: Reg, queue: Storage, arg: Storage },
}

impl Queue {
    /// The queueing or dispatching instruction in `i`'s bytes, or `None` when `i` is not one.
    pub fn decode(i: &Insn) -> Option<Queue> {
        let r = &i.raw;
        let hi = Reg::new(r[1] >> 4);
        let lo = r[1] & 15;
        let op23 = || Storage::from_bytes(r[2], r[3]);
        Some(match r[0] {
            0x0D => match lo {
                0x0 => Queue::Etd,
                0x1 => Queue::Dtd,
                0x2 => Queue::Rmcm,
                0x4 => Queue::Ti { code: hi },
                0x9 => Queue::CurrentTde { tde: hi },
                0xA => Queue::MonitoredTdeNoop,
                _ => return None,
            },
            0x55 => Queue::BitAddress { byte: hi, bit: Reg::new(lo), map: op23() },
            0x66 => Queue::Sendc { options: Imm8::new(r[1]), counter: op23() },
            0x67 => Queue::Recc { options: Imm8::new(r[1]), counter: op23() },
            0x68 => Queue::Sendm { msg: hi, options: Imm4::new(lo), queue: op23() },
            0x69 => Queue::Sendmw { msg: hi, search: Imm4::new(lo), queue: op23() },
            0x6C => Queue::Eqm { msg: hi, options: Imm4::new(lo), queue: op23() },
            0x6D => match lo {
                0x0 => Queue::Eqtde { tde: hi, queue: op23() },
                0x1 => Queue::Dqtde { tde: hi, queue: op23() },
                0x6 => Queue::Dtdq { op: op23() },
                0x8 => Queue::Form6d8 { op: op23() },
                0xE => Queue::ExchangePriority { priority: hi, tde: op23() },
                _ => return None,
            },
            0xD9 => Queue::Recm { msg: hi, search: Imm4::new(lo), queue: op23(), key: Storage::from_bytes(r[4], r[5]) },
            0xDA => Queue::Dqm { msg: hi, search: Imm4::new(lo), queue: op23(), key: Storage::from_bytes(r[4], r[5]) },
            0x79 if lo == 0xE => Queue::Sttdh { source: hi },
            0xB6 => Queue::DequeueByKey { msg: hi, search: Imm4::new(lo), queue: op23(), arg: Storage::from_bytes(r[4], r[5]) },
            0xB3 => Queue::FindByKey { msg: hi, search: Imm4::new(lo), queue: op23(), arg: Storage::from_bytes(r[4], r[5]) },
            0xBE if lo == 0xF => Queue::Dqmkm { msg: hi, queue: op23(), arg: Storage::from_bytes(r[4], r[5]) },
            _ => return None,
        })
    }

    /// The name: this crate's name, or for the forms it leaves unnamed the dotted
    /// opcode.extender (`0D.9`), or the opcode alone (`55`).
    /// The status: the S/38's are documented, the AS/400 additions undocumented.
    pub fn name(self) -> Name {
        use Status::*;
        let (mnemonic, status) = match self {
            Queue::Etd => ("ETD", Documented),
            Queue::Dtd => ("DTD", Documented),
            Queue::Rmcm => ("RMCM", Documented),
            Queue::Ti { .. } => ("TI", Documented),
            Queue::CurrentTde { .. } => ("0D.9", Undocumented),
            Queue::MonitoredTdeNoop => ("0D.A", Undocumented),
            Queue::BitAddress { .. } => ("55", Undocumented),
            Queue::Sendc { .. } => ("SENDC", Documented),
            Queue::Recc { .. } => ("RECC", Documented),
            Queue::Sendm { .. } => ("SENDM", Documented),
            Queue::Sendmw { .. } => ("SENDMW", Documented),
            Queue::Eqm { .. } => ("EQM", Documented),
            Queue::Eqtde { .. } => ("EQTDE", Documented),
            Queue::Dqtde { .. } => ("DQTDE", Documented),
            Queue::Dtdq { .. } => ("DTDQ", Documented),
            Queue::Form6d8 { .. } => ("6D.8", Undocumented),
            Queue::ExchangePriority { .. } => ("6D.E", Undocumented),
            Queue::Recm { .. } => ("RECM", Documented),
            Queue::Dqm { .. } => ("DQM", Documented),
            Queue::Sttdh { .. } => ("STTDH", Undocumented),
            Queue::DequeueByKey { .. } => ("B6", Undocumented),
            Queue::FindByKey { .. } => ("B3", Undocumented),
            Queue::Dqmkm { .. } => ("DQMKM", Undocumented),
        };
        Name { mnemonic, status }
    }

    /// The operands as text, in the named style (empty for ETD, DTD, RMCM and `0D.A`).
    pub fn operands(self) -> String {
        match self {
            Queue::Etd | Queue::Dtd | Queue::Rmcm | Queue::MonitoredTdeNoop => String::new(),
            Queue::Ti { code } => format!("R{code}"),
            Queue::CurrentTde { tde } => format!("B{tde}"),
            Queue::BitAddress { byte, bit, map } => format!("B{byte},R{bit},{map}"),
            Queue::Sendc { options, counter } | Queue::Recc { options, counter } => format!("{counter},{options}"),
            Queue::Sendm { msg, options, queue } | Queue::Eqm { msg, options, queue } => format!("B{msg},{options},{queue}"),
            Queue::Sendmw { msg, search, queue } => format!("B{msg},{search},{queue}"),
            Queue::Eqtde { tde, queue } | Queue::Dqtde { tde, queue } => format!("B{tde},{queue}"),
            Queue::Dtdq { op } | Queue::Form6d8 { op } => format!("{op}"),
            Queue::ExchangePriority { priority, tde } => format!("W{priority},{tde}"),
            Queue::Recm { msg, search, queue, key } | Queue::Dqm { msg, search, queue, key } => {
                format!("B{msg},{search},{queue},{key}")
            }
            Queue::DequeueByKey { msg, search, queue, arg } | Queue::FindByKey { msg, search, queue, arg } => {
                format!("B{msg},{search},{queue},{arg}")
            }
            Queue::Dqmkm { msg, queue, arg } => format!("B{msg},{queue},{arg}"),
            Queue::Sttdh { source } => format!("R{source}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decode::{decode, ilen};

    /// Whether opcode `op` with second byte `second` is one of the family's forms.
    fn ours(op: u8, second: u8) -> bool {
        match op {
            0x55 | 0x66 | 0x67 | 0x68 | 0x69 | 0x6C | 0xD9 | 0xDA | 0xB3 | 0xB6 => true,
            0x0D => matches!(second & 15, 0x0 | 0x1 | 0x2 | 0x4 | 0x9 | 0xA),
            0x6D => matches!(second & 15, 0x0 | 0x1 | 0x6 | 0x8 | 0xE),
            0x79 => second & 15 == 0xE,
            0xBE => second & 15 == 0xF,
            _ => false,
        }
    }

    /// Every queueing and dispatching form decodes to the family, `Insn::name` names it by the
    /// family's mnemonic, and it prints; no other form decodes to it.
    #[test]
    fn the_queue_opcodes_and_only_they_decode_to_the_family() {
        let seconds: Vec<u8> = [0x00u8, 0xA5].into_iter().chain((0..16).map(|e| 0x10 | e)).collect();
        for op in 0..=255u8 {
            for &second in &seconds {
                let mut b = vec![op, second, 0x20, 0x34, 0x10, 0x56];
                b.truncate(ilen(op));
                let i = decode(&b, 0x1000).unwrap();
                match Queue::decode(&i) {
                    Some(q) => {
                        assert!(ours(op, second), "{op:02X} {second:02X} is not a queue form");
                        assert_eq!(q.name().mnemonic, i.name().unwrap().mnemonic, "{op:02X} {second:02X}");
                        assert!(!q.name().mnemonic.is_empty());
                        let none = matches!(q, Queue::Etd | Queue::Dtd | Queue::Rmcm | Queue::MonitoredTdeNoop);
                        assert_eq!(q.operands().is_empty(), none, "{op:02X} {second:02X}");
                    }
                    None => assert!(!ours(op, second), "{op:02X} {second:02X} did not decode"),
                }
            }
        }
    }

    #[test]
    fn operands_are_the_bytes_the_formats_give() {
        let i = decode(&[0x66, 0x01, 0x30, 0x40], 0).unwrap();
        assert_eq!(Queue::decode(&i), Some(Queue::Sendc { options: Imm8::new(1), counter: Storage::from_bytes(0x30, 0x40) }));
        assert_eq!(Queue::decode(&i).unwrap().operands(), "040(B3),01");
        let i = decode(&[0x68, 0x71, 0x50, 0x08], 0).unwrap();
        assert_eq!(
            Queue::decode(&i),
            Some(Queue::Sendm { msg: Reg::new(7), options: Imm4::new(1), queue: Storage::from_bytes(0x50, 0x08) })
        );
        let i = decode(&[0x69, 0x4E, 0x50, 0x00], 0).unwrap();
        assert_eq!(
            Queue::decode(&i),
            Some(Queue::Sendmw { msg: Reg::new(4), search: Imm4::new(0xE), queue: Storage::from_bytes(0x50, 0x00) })
        );
        assert_eq!(Queue::decode(&i).unwrap().operands(), "B4,E,000(B5)");
        let i = decode(&[0xD9, 0x2E, 0x30, 0x10, 0x40, 0x20], 0).unwrap();
        assert_eq!(
            Queue::decode(&i),
            Some(Queue::Recm {
                msg: Reg::new(2),
                search: Imm4::new(0xE),
                queue: Storage::from_bytes(0x30, 0x10),
                key: Storage::from_bytes(0x40, 0x20)
            })
        );
        assert_eq!(Queue::decode(&i).unwrap().operands(), "B2,E,010(B3),020(B4)");
        let i = decode(&[0x55, 0x7C, 0x50, 0x40], 0).unwrap();
        assert_eq!(Queue::decode(&i), Some(Queue::BitAddress { byte: Reg::new(7), bit: Reg::new(0xC), map: Storage::from_bytes(0x50, 0x40) }));
        let i = decode(&[0x6D, 0xBE, 0x00, 0x00], 0).unwrap();
        assert_eq!(Queue::decode(&i), Some(Queue::ExchangePriority { priority: Reg::new(0xB), tde: Storage::from_bytes(0, 0) }));
        let i = decode(&[0x0D, 0x29], 0).unwrap();
        assert_eq!(Queue::decode(&i), Some(Queue::CurrentTde { tde: Reg::new(2) }));
        let i = decode(&[0x79, 0x5E, 0x00, 0x00], 0).unwrap();
        assert_eq!(Queue::decode(&i), Some(Queue::Sttdh { source: Reg::new(5) }));
        let i = decode(&[0xB6, 0xA8, 0x02, 0x20, 0x20, 0x00], 0).unwrap();
        assert_eq!(
            Queue::decode(&i),
            Some(Queue::DequeueByKey {
                msg: Reg::new(0xA),
                search: Imm4::new(8),
                queue: Storage::from_bytes(0x02, 0x20),
                arg: Storage::from_bytes(0x20, 0x00)
            })
        );
        assert_eq!(Queue::decode(&i).unwrap().operands(), "BA,8,220(B0),000(B2)");
        let i = decode(&[0xB3, 0xA8, 0x02, 0x20, 0x20, 0x00], 0).unwrap();
        assert!(matches!(Queue::decode(&i), Some(Queue::FindByKey { .. })));
        let i = decode(&[0x0D, 0x02], 0).unwrap();
        assert_eq!(Queue::decode(&i), Some(Queue::Rmcm));
        // DQMKM BD,000(BC),3B0(B3)
        let i = decode(&[0xBE, 0xDF, 0xC0, 0x00, 0x33, 0xB0], 0).unwrap();
        assert_eq!(
            Queue::decode(&i),
            Some(Queue::Dqmkm { msg: Reg::new(0xD), queue: Storage::from_bytes(0xC0, 0x00), arg: Storage::from_bytes(0x33, 0xB0) })
        );
        assert_eq!(Queue::decode(&i).unwrap().name().mnemonic, "DQMKM");
        assert_eq!(Queue::decode(&i).unwrap().operands(), "BD,000(BC),3B0(B3)");
        // the other BE extenders are not queue forms
        for e in 0..15u8 {
            let i = decode(&[0xBE, 0xD0 | e, 0xC0, 0x00, 0x33, 0xB0], 0).unwrap();
            assert_eq!(Queue::decode(&i), None, "BE e{e:X}");
        }
        let i = decode(&[0x0D, 0x26], 0).unwrap();
        assert_eq!(Queue::decode(&i), None);
        let i = decode(&[0x6D, 0x07, 0x00, 0x00], 0).unwrap();
        assert_eq!(Queue::decode(&i), None);
    }
}
