//! A failure of the machine's, and why.

use std::fmt;

/// What the machine could not do, in words: an argument it cannot take, something asked of it
/// in a state it cannot do it in, a real address no storage answers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MachineError {
    pub message: String,
}

impl MachineError {
    pub fn new(message: impl Into<String>) -> Self {
        MachineError { message: message.into() }
    }
}

impl fmt::Display for MachineError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for MachineError {}

pub type MachineResult<T> = Result<T, MachineError>;
