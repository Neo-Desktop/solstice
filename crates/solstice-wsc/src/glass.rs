//! A station's glass, shared between the card and a terminal: the card publishes a copy of the
//! station after it runs, and takes the keys a terminal queued.  One per station per process: the
//! machine builds a new card at every IPL, and the terminals stay.

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex, OnceLock};

use solstice_devices::twinax_station::TwinaxStation;

#[derive(Debug, Default)]
pub struct Glass {
    /// The station as the card last published it; `None` before a card runs.
    pub station: Option<TwinaxStation>,
    /// Scan codes typed and not yet taken by the card (it hands them to the station while its
    /// four-key buffer has room).
    pub keys: VecDeque<u8>,
}

pub type SharedGlass = Arc<Mutex<Glass>>;

/// The process's glass of the station `key` names (the card names its stations' keys).
pub fn shared(key: u32) -> SharedGlass {
    static GLASSES: OnceLock<Mutex<BTreeMap<u32, SharedGlass>>> = OnceLock::new();
    let mut all = GLASSES.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner());
    Arc::clone(all.entry(key).or_default())
}
