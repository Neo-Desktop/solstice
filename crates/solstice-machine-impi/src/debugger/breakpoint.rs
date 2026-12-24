//! Breakpoints: what stops the machine for the debugger, and in which task.

use std::fmt;

use solstice_cpu_impi::address::{RealAddress, Tde, VirtualAddress};

/// A breakpoint's number, as the client names it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct BreakpointId(pub u32);

impl fmt::Display for BreakpointId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// The bytes a watchpoint covers, `[from, to)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Watched {
    /// By virtual address: an access through the V=R alias of the frame holding the page is
    /// seen too.
    Virtual { from: VirtualAddress, to: VirtualAddress },
    Real { from: RealAddress, to: RealAddress },
}

impl Watched {
    /// Whether `[at, at + len)` meets the watched bytes.
    pub fn meets(&self, at: u64, len: u64) -> bool {
        let (from, to) = match *self {
            Watched::Virtual { from, to } => (from.bits(), to.bits()),
            Watched::Real { from, to } => (u64::from(from.bits()), u64::from(to.bits())),
        };
        at < to && at + len > from
    }
}

/// What a breakpoint stops on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Trigger {
    /// The instruction at this address is about to execute.
    Instruction(VirtualAddress),
    /// A program exception (`code: None` = any), optionally only at this instruction.
    Exception { code: Option<u8>, at: Option<VirtualAddress> },
    /// An access to the watched bytes: reported after the instruction that made it.
    Access { watched: Watched, read: bool, write: bool },
    /// A store that leaves these bytes in main store anywhere (`None` = any byte): checked
    /// after the instruction, around every range it wrote, so a byte-by-byte copy is caught
    /// when its last byte lands.
    Value(Vec<Option<u8>>),
}

#[derive(Clone, Debug)]
pub struct Breakpoint {
    pub id: BreakpointId,
    pub trigger: Trigger,
    /// Only in this task.
    pub task: Option<Tde>,
    /// Report and run on instead of stopping.
    pub log: bool,
    /// Hits to pass over before the first that counts.
    pub ignore: u64,
    pub hits: u64,
}

impl Breakpoint {
    pub fn applies_to(&self, task: Option<Tde>) -> bool {
        self.task.is_none() || self.task == task
    }

    /// A hit counted: whether it is past the ones to ignore.
    pub fn hit(&mut self) -> bool {
        self.hits += 1;
        self.hits > self.ignore
    }
}

impl fmt::Display for Breakpoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: ", self.id)?;
        match &self.trigger {
            Trigger::Instruction(at) => write!(f, "break at {at}")?,
            Trigger::Exception { code, at } => {
                match code {
                    Some(c) => write!(f, "exception {c:02X}")?,
                    None => write!(f, "exception *")?,
                }
                if let Some(at) = at {
                    write!(f, " at {at}")?;
                }
            }
            Trigger::Access { watched, read, write } => {
                let mode = format!("{}{}", if *read { "r" } else { "" }, if *write { "w" } else { "" });
                match watched {
                    Watched::Virtual { from, to } => write!(f, "watch {mode} {:X}..{:X}", from.bits(), to.bits())?,
                    Watched::Real { from, to } => write!(f, "watch {mode} r:{:X}..{:X}", from.bits(), to.bits())?,
                }
            }
            Trigger::Value(pattern) => {
                let text: String = pattern.iter().map(|b| b.map_or("..".to_string(), |b| format!("{b:02x}"))).collect();
                write!(f, "value watch {text}")?;
            }
        }
        if let Some(t) = self.task {
            write!(f, " task {:06X}", t.0.bits())?;
        }
        if self.log {
            write!(f, " log")?;
        }
        if self.ignore > 0 {
            write!(f, " ignore {}", self.ignore)?;
        }
        write!(f, "  hits {}", self.hits)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_breakpoint_counts_past_its_ignores_and_names_itself() {
        let mut b = Breakpoint {
            id: BreakpointId(3),
            trigger: Trigger::Access { watched: Watched::Real { from: RealAddress::new(0x6000), to: RealAddress::new(0x6010) }, read: false, write: true },
            task: Some(Tde(RealAddress::new(0xD37200))),
            log: false,
            ignore: 1,
            hits: 0,
        };
        assert!(!b.hit());
        assert!(b.hit());
        assert_eq!(b.to_string(), "3: watch w r:6000..6010 task D37200 ignore 1  hits 2");
        assert!(b.applies_to(Some(Tde(RealAddress::new(0xD37200)))));
        assert!(!b.applies_to(None));
        let Trigger::Access { watched, .. } = b.trigger else { unreachable!() };
        assert!(watched.meets(0x600F, 1) && !watched.meets(0x6010, 4));
    }
}
