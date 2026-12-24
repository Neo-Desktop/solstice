//! The PowerPC AS processor's ledgers, read-only: what an instrument reads that no curated read
//! carries.
//!
//! [`Ledgers`] is the one view of the processor's counters and logs an observer is given.  It
//! hands out plain values and shared references to plain data -- no register file, no storage,
//! no arm, and nothing behind a `Cell`, a `RefCell` or an atomic -- so nothing reached through it
//! can change the machine.  (The processor itself is not handed out: its external-line wake-up
//! flag is a shared cell, and its `&self` surface is not a read-only one.)

use solstice_cpu_ppcas::clock::{ClockStats, ClockTrace};
use solstice_cpu_ppcas::callout::CalloutWhy;
use solstice_cpu_ppcas::probes::{RfiWatch, SystemCallRecord, TagLedger};
use solstice_cpu_ppcas::tags::Loss;
use solstice_cpu_ppcas::HotSite;

use solstice_cpu_ppcas::Cpu;

/// The processor's ledgers as they stand, read-only.
#[derive(Clone, Copy)]
pub struct Ledgers<'a> {
    cpu: &'a Cpu,
}

impl<'a> Ledgers<'a> {
    pub(crate) fn new(cpu: &'a Cpu) -> Ledgers<'a> {
        Ledgers { cpu }
    }

    /// Why each callout happened, charged to the first test that fired.
    pub fn callout_why(&self) -> CalloutWhy {
        self.cpu.host.why
    }

    /// The hot site at REAL `real`: its budget left and its executions.
    pub fn site(&self, real: u64) -> Option<HotSite> {
        self.cpu.host.hot.get(&real).copied()
    }

    /// The hot site at EFFECTIVE address `ea`.
    pub fn ea_site(&self, ea: u64) -> Option<HotSite> {
        self.cpu.host.hot_ea.get(&ea).copied()
    }

    /// The tag-test ledger: `sel`, `txer`, the untagged answers, the `lq` log.
    pub fn tags(&self) -> &'a TagLedger {
        &self.cpu.probes.tags
    }

    /// The last `lq`: `(pc, ea, real, tag)`.
    pub fn last_lq(&self) -> (u64, u64, u64, bool) {
        self.cpu.probes.tags.last_lq
    }

    /// Whether the per-quadword tag-provenance ledger is kept, and how many quadwords it holds.
    pub fn tag_provenance_kept(&self) -> (bool, usize) {
        (self.cpu.tags.provenance_enabled(), self.cpu.tags.provenance_len())
    }

    /// The quadword at `real`: tagged now, the last loss of its tag, and the last host write to
    /// its page as `(step, source)`.
    pub fn tag_provenance(&self, real: u64) -> (bool, Option<Loss>, Option<(u64, u8)>) {
        self.cpu.tags.provenance(real)
    }

    /// Every `sc` the guest issued, by call code.
    pub fn system_calls(&self) -> &'a std::collections::BTreeMap<u64, SystemCallRecord> {
        &self.cpu.probes.sc.by_code
    }

    /// The first return into problem state inside the armed segment.
    pub fn rfi(&self) -> RfiWatch {
        self.cpu.probes.rfi
    }

    /// `slbie` / `slbia` executions.
    pub fn slb_invalidates(&self) -> u64 {
        self.cpu.probes.slb_invalidates
    }

    /// The clock trace: every timer event, up to its cap.
    pub fn clock_trace(&self) -> &'a ClockTrace {
        &self.cpu.clock.trace
    }

    /// The clock's counters (decrementer deliveries and masks, time-base reads, ...).
    pub fn clock_stats(&self) -> &'a ClockStats {
        &self.cpu.clock.stats
    }

    /// `(hits, misses, flushes)` of the translation cache.
    pub fn tlb_stats(&self) -> (u64, u64, u64) {
        let t = &self.cpu.tlb;
        (t.hits, t.misses, t.flushes)
    }

    /// The translation cache's flushes by cause: `(tlbie, SDR1 write, host write)`.
    pub fn tlb_flush_causes(&self) -> (u64, u64, u64) {
        let t = &self.cpu.tlb;
        (t.flush_tlbie, t.flush_sdr1, t.flush_foreign)
    }

    /// The translation verifier: hits checked against a fresh search, and the disagreements
    /// `(ea, cached, fresh)`.
    pub fn tlb_verify(&self) -> (u64, &'a [(u64, u64, u64)]) {
        let t = &self.cpu.tlb;
        (t.verified, &t.mismatches)
    }
}
