//! Declared patches: the one way the environment writes the guest's control flow.  A patch is declared
//! before the run starts, printed in the run's configuration banner, applied at its effective
//! address every time the processor reaches it, and accounted for at the end.

use solstice_machine_ppcas::PowerPcMachine;
use std::collections::BTreeMap;

use solstice_machine_ppcas::machine::{Machine, Register};

const M64: u64 = 0xFFFF_FFFF_FFFF_FFFF;

/// What a patch does when its instruction is reached.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PatchAction {
    /// Return to the caller through the link register; the instruction does not execute.
    Return,
    /// Jump to `target`; the instruction does not execute.
    Redirect(u64),
    /// Set a register; the instruction executes.
    Register(Register, u64),
}

impl PatchAction {
    pub fn name(&self) -> &'static str {
        match self {
            PatchAction::Return => "return",
            PatchAction::Redirect(_) => "redirect",
            PatchAction::Register(..) => "set-register",
        }
    }
}

/// One declared patch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Patch {
    pub ea: u64,
    pub action: PatchAction,
    pub reason: String,
    /// The instruction word the patch was declared over, when it is one found in the code: it
    /// applies only while that word is at its address (a page frame may hold other code later).
    pub over: Option<u32>,
}

/// The declared patches, armed in the processor as hot effective addresses.
#[derive(Default)]
pub struct Patches {
    entries: Vec<(Patch, u64)>,
    at: BTreeMap<u64, usize>,
    pub frozen: bool,
}

impl Patches {
    /// Arm a declared patch.  Refused once the run has started, or twice at one address.
    pub fn declare(&mut self, m: &mut Machine, patch: Patch) -> Result<(), String> {
        if self.frozen {
            return Err(format!("a patch must be declared before the run starts: {patch:?}"));
        }
        let ea = patch.ea & M64;
        if self.at.contains_key(&ea) {
            return Err(format!("two patches declared at EA {ea:#x}"));
        }
        self.at.insert(ea, self.entries.len());
        self.entries.push((patch, 0));
        m.hot_ea_add(ea);
        Ok(())
    }

    /// The word the patch at `ea` was declared over, if it names one.
    pub fn over(&self, ea: u64) -> Option<u32> {
        self.at.get(&(ea & M64)).and_then(|i| self.entries[*i].0.over)
    }

    pub fn is_at(&self, ea: u64) -> bool {
        self.at.contains_key(&(ea & M64))
    }

    pub fn addresses(&self) -> impl Iterator<Item = u64> + '_ {
        self.at.keys().copied()
    }

    /// Apply the patch declared at `ea`.  Returns (applied, first): whether the instruction
    /// does not execute, and the patch when this is its first application.
    pub fn apply(&mut self, m: &mut Machine, ea: u64) -> (bool, Option<Patch>) {
        let Some(i) = self.at.get(&(ea & M64)).copied() else { return (false, None) };
        let (patch, applications) = &mut self.entries[i];
        *applications += 1;
        let first = (*applications == 1).then(|| patch.clone());
        match patch.action {
            PatchAction::Return => {
                m.write(Register::Pc, m.read(Register::Lr) & M64);
                (true, first)
            }
            PatchAction::Redirect(target) => {
                m.write(Register::Pc, target & M64);
                (true, first)
            }
            PatchAction::Register(r, value) => {
                m.write(r, value);
                (false, first)
            }
        }
    }

    /// The declared patches, one line each, for the configuration banner.
    pub fn lines(&self) -> Vec<String> {
        self.entries
            .iter()
            .map(|(p, _)| {
                let what = match &p.action {
                    PatchAction::Return => "return".to_string(),
                    PatchAction::Redirect(t) => format!("redirect to {t:#x}"),
                    PatchAction::Register(r, v) => format!("set-register {r} <- {v:#x}"),
                };
                format!("patch:   {what} at EA {:#018x} -- {}", p.ea & M64, p.reason)
            })
            .collect()
    }

    /// (patch, applications) for the end-of-run report.
    pub fn ledger(&self) -> Vec<(&Patch, u64)> {
        self.entries.iter().map(|(p, n)| (p, *n)).collect()
    }
}

// -- the state file (`solstice_formats::state`)
impl Patches {
    /// How often each declared patch ran, and whether the table is closed.  The patches
    /// themselves are the declaration's, armed again by the build.
    pub fn save_state(&self, w: &mut solstice_formats::state::Writer) {
        w.put(&self.entries.iter().map(|(_, n)| *n).collect::<Vec<u64>>());
        w.bool(self.frozen);
    }

    pub fn load_state(&mut self, r: &mut solstice_formats::state::Reader) -> Result<(), solstice_formats::state::StateError> {
        let counts: Vec<u64> = r.get()?;
        if counts.len() != self.entries.len() {
            return Err(r.error(&format!("{} patch(es) in the state, {} declared here", counts.len(), self.entries.len())));
        }
        for (e, n) in self.entries.iter_mut().zip(counts) {
            e.1 = n;
        }
        self.frozen = r.bool()?;
        Ok(())
    }
}
