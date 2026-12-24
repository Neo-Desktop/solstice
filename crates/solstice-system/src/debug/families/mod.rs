//! The debugger's command families beyond the core's: each its own module, its commands one
//! variant of [`FamilyCommand`], performed on the emulation thread with the context the core's
//! commands have ([`crate::debug::Cx`]).  A new family is a module here, a variant below and
//! its arm in each of the three matches.

pub mod checkpoint;
pub mod conditions;
pub mod disk_writes;
pub mod mutation;
pub mod unnamed;
pub mod screen;
pub mod symbols;
pub mod watch;

use solstice_formats::json::Object;

use super::{Cx, DebugError, Reply};

/// A family's command.
#[derive(Clone, Debug, PartialEq)]
pub enum FamilyCommand {
    Mutation(mutation::Command),
    Symbols(symbols::Command),
    Watch(watch::Command),
    Checkpoint(checkpoint::Command),
    Screen(screen::Command),
}

impl FamilyCommand {
    pub fn name(&self) -> &'static str {
        match self {
            FamilyCommand::Mutation(c) => c.name(),
            FamilyCommand::Symbols(c) => c.name(),
            FamilyCommand::Watch(c) => c.name(),
            FamilyCommand::Checkpoint(c) => c.name(),
            FamilyCommand::Screen(c) => c.name(),
        }
    }

    pub fn answered_running(&self) -> bool {
        match self {
            FamilyCommand::Mutation(c) => c.answered_running(),
            FamilyCommand::Symbols(c) => c.answered_running(),
            FamilyCommand::Watch(c) => c.answered_running(),
            FamilyCommand::Checkpoint(c) => c.answered_running(),
            FamilyCommand::Screen(c) => c.answered_running(),
        }
    }
}

/// Perform a family's command.
pub(crate) fn execute(cmd: FamilyCommand, cx: &mut Cx<'_, '_>) -> Result<Reply, DebugError> {
    match cmd {
        FamilyCommand::Mutation(c) => mutation::execute(c, cx),
        FamilyCommand::Symbols(c) => symbols::execute(c, cx),
        FamilyCommand::Watch(c) => watch::execute(c, cx),
        FamilyCommand::Checkpoint(c) => checkpoint::execute(c, cx),
        FamilyCommand::Screen(c) => screen::execute(c, cx),
    }
}

/// A family's commands as the native API names them: an `op` (`"watch.add"`) and the request's
/// other members as its arguments.  A family whose module has commands replaces its line below
/// with its own `impl` beside its `Command` (the argument helpers are `crate::debug::native::args`).
pub trait FamilyOps: Sized {
    /// The command `op` names with `args`; `None` when `op` is not the family's.
    fn from_op(op: &str, args: &Object) -> Option<Result<Self, DebugError>> {
        let _ = (op, args);
        None
    }
}

impl FamilyOps for mutation::Command {
    fn from_op(op: &str, args: &Object) -> Option<Result<Self, DebugError>> {
        mutation::Command::from_request(op, args).map(|r| r.map_err(|e| DebugError::new("bad-request", e)))
    }
}

impl FamilyOps for symbols::Command {
    fn from_op(op: &str, args: &Object) -> Option<Result<Self, DebugError>> {
        symbols::Command::from_request(op, args).map(|r| r.map_err(|e| DebugError::new("bad-request", e)))
    }
}

impl FamilyOps for watch::Command {
    fn from_op(op: &str, args: &Object) -> Option<Result<Self, DebugError>> {
        watch::Command::from_op(op, args)
    }
}

/// `checkpoint.save`, `.restore`, `.delete`: `name`; `.fork`: `name`, `from` (optional);
/// `.list`.
impl FamilyOps for checkpoint::Command {
    fn from_op(op: &str, args: &Object) -> Option<Result<Self, DebugError>> {
        use checkpoint::Command as C;
        let text = |k: &str| match args.get(k) {
            None | Some(solstice_formats::json::Value::Null) => Ok(None),
            Some(solstice_formats::json::Value::String(s)) => Ok(Some(s.clone())),
            Some(_) => Err(DebugError::new("bad-request", format!("{op}: \"{k}\" is a name"))),
        };
        let name = || text("name")?.ok_or_else(|| DebugError::new("bad-request", format!("{op}: \"name\" is required")));
        Some(match op {
            "checkpoint.save" => name().map(|name| C::Save { name }),
            "checkpoint.restore" => name().map(|name| C::Restore { name }),
            "checkpoint.delete" => name().map(|name| C::Delete { name }),
            "checkpoint.fork" => name().and_then(|name| Ok(C::Fork { name, from: text("from")? })),
            "checkpoint.list" => Ok(C::List),
            _ => return None,
        })
    }
}

/// The family command `op` names, from whichever family claims it; `None` when none does.
pub fn from_op(op: &str, args: &Object) -> Option<Result<FamilyCommand, DebugError>> {
    fn claim<C: FamilyOps>(op: &str, args: &Object, wrap: fn(C) -> FamilyCommand) -> Option<Result<FamilyCommand, DebugError>> {
        C::from_op(op, args).map(|r| r.map(wrap))
    }
    claim(op, args, FamilyCommand::Mutation)
        .or_else(|| claim(op, args, FamilyCommand::Symbols))
        .or_else(|| claim(op, args, FamilyCommand::Watch))
        .or_else(|| claim(op, args, FamilyCommand::Checkpoint))
        .or_else(|| claim(op, args, FamilyCommand::Screen))
}
