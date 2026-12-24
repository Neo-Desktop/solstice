//! The last instructions the processor started, with the task each ran in: what a stop report
//! and the observers show of the moments before.

use std::collections::VecDeque;

use crate::address::{Step, Tde, VirtualAddress};

/// One instruction started.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RingEntry {
    /// The step it counted as.
    pub step: Step,
    pub at: VirtualAddress,
    pub task: Option<Tde>,
    raw: [u8; 6],
}

impl RingEntry {
    pub fn new(step: Step, at: VirtualAddress, task: Option<Tde>, raw: [u8; 6]) -> RingEntry {
        RingEntry { step, at, task, raw }
    }

    /// The six bytes fetched (a snapshot's).
    pub fn raw(&self) -> [u8; 6] {
        self.raw
    }

    /// The instruction's bytes, as fetched.
    pub fn bytes(&self) -> &[u8] {
        &self.raw[..crate::decode::ilen(self.raw[0])]
    }
}

/// The last `capacity` instructions started, oldest first. A capacity of 0 keeps none.
#[derive(Clone, Debug, Default)]
pub struct Ring {
    capacity: usize,
    entries: VecDeque<RingEntry>,
}

impl Ring {
    pub fn with_capacity(capacity: usize) -> Ring {
        Ring { capacity, entries: VecDeque::with_capacity(capacity) }
    }

    pub fn capacity(&self) -> usize {
        self.capacity
    }

    /// `entry` kept, the oldest dropped when full.
    pub fn record(&mut self, entry: RingEntry) {
        if self.capacity == 0 {
            return;
        }
        if self.entries.len() >= self.capacity {
            self.entries.pop_front();
        }
        self.entries.push_back(entry);
    }

    /// Oldest first.
    pub fn iter(&self) -> impl DoubleEndedIterator<Item = &RingEntry> {
        self.entries.iter()
    }

    /// The last `n`, oldest first.
    pub fn last(&self, n: usize) -> impl Iterator<Item = &RingEntry> {
        self.entries.iter().skip(self.entries.len().saturating_sub(n))
    }

    pub fn newest(&self) -> Option<&RingEntry> {
        self.entries.back()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::address::RealAddress;

    fn entry(step: u64) -> RingEntry {
        RingEntry::new(Step(step), VirtualAddress::new(0x1000 + step), Some(Tde(RealAddress::new(0xD37200))), [0x6E, 0x07, 0x07, 0xB2, 0, 0])
    }

    #[test]
    fn a_ring_keeps_the_last_entries_oldest_first() {
        let mut ring = Ring::with_capacity(3);
        (1..=5).for_each(|s| ring.record(entry(s)));
        assert_eq!(ring.iter().map(|e| e.step.0).collect::<Vec<_>>(), [3, 4, 5]);
        assert_eq!(ring.last(2).map(|e| e.step.0).collect::<Vec<_>>(), [4, 5]);
        assert_eq!(ring.newest().map(|e| e.bytes()), Some(&[0x6E, 0x07, 0x07, 0xB2][..]));
    }

    #[test]
    fn a_ring_of_no_capacity_keeps_nothing() {
        let mut ring = Ring::default();
        ring.record(entry(1));
        assert!(ring.is_empty());
    }
}
