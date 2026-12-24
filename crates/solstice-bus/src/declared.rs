//! `Declared<T>` — a value we assert to the guest, carrying where it came from.
//!
//! Every byte the machine hands the guest is either DERIVED from the request and
//! the device's state, or DECLARED.  A declaration is not a defect — the pre-boot
//! firmware is not available, so some values must be supplied — but an
//! UNATTRIBUTED one is.  Wrapping them in a type means `declarations()` can print
//! the whole set with its sources in the run banner.

use core::fmt;

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Declared<T> {
    value: T,
    /// Where this value comes from, or the admission that nothing justifies it
    /// yet.
    pub source: &'static str,
}

impl<T> Declared<T> {
    pub const fn new(value: T, source: &'static str) -> Self {
        Declared { value, source }
    }
    pub const fn get(&self) -> &T {
        &self.value
    }
    pub fn set(&mut self, value: T, source: &'static str) {
        self.value = value;
        self.source = source;
    }
    /// True when the source line says the value is not yet justified.
    pub fn is_unjustified(&self) -> bool {
        self.source.starts_with("unjustified")
    }
}

impl<T: Copy> Declared<T> {
    pub const fn value(&self) -> T {
        self.value
    }
}

impl<T: fmt::Debug> fmt::Debug for Declared<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?} ({})", self.value, self.source)
    }
}

/// The op-end status a completed command reports.
///
/// `0x01000000` is not derived from the command; it is declared here, once,
/// with that admission attached, instead of appearing as a literal in many
/// places.
pub const STATUS_COMPLETED: Declared<u32> = Declared::new(
    0x0100_0000,
    "unjustified — the completed op-end status, not derived from the command; the guest accepts it",
);

/// An IPCF open or close completes with zero: the open path's own reply gate
/// carries the information, the status word is plain success.
pub const STATUS_OPEN: Declared<u32> = Declared::new(0, "required — an IPCF open or close completes with 0; the open's reply gate carries the information");

/// The failed-start status, used where the model deliberately NACKs a command
/// it does not implement (`0x0441` StartMeas).
pub const STATUS_NACK: Declared<u32> =
    Declared::new(0x0200_0001, "declared — the failed-start status, for a command the model does not implement (StartMeas)");


// -- the state file (`solstice_formats::state`)
impl<T: solstice_formats::state::State> solstice_formats::state::State for Declared<T> {
    fn put(&self, w: &mut solstice_formats::state::Writer) {
        w.put(&self.value);
        w.put(&self.source);
    }
    fn get(r: &mut solstice_formats::state::Reader) -> Result<Self, solstice_formats::state::StateError> {
        Ok(Declared { value: r.get()?, source: r.get()? })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_declaration_carries_its_source_and_admits_when_it_has_none() {
        assert_eq!(STATUS_COMPLETED.value(), 0x0100_0000);
        assert!(STATUS_COMPLETED.is_unjustified());
        assert!(!STATUS_OPEN.is_unjustified());
        assert!(format!("{STATUS_COMPLETED:?}").contains("unjustified"));
    }
}
