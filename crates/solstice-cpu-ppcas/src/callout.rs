//! The callout link: when [`crate::Cpu::run`] returns control to the machine that drives it.
//!
//! The machine runs the interpreter for as long as it can and is called out only when one
//! of its own conditions fires: an instruction fetched from a hot real address or at a hot
//! effective address, a step deadline, the instruction after a hot one, every instruction
//! while a trace is on, or every instruction of a thread whose stack lives in a chosen
//! segment.  A callout leaves the instruction unexecuted; the host runs its hook and calls
//! `run` again.  If the host moved the program counter meanwhile the instruction at the new
//! address is a fresh step with its own callout; if it did not, the pending instruction
//! executes without being counted twice.

use std::collections::{HashMap, HashSet};

/// The budgets of a site that never runs out (`solstice_processor`): [`BUDGET_ALWAYS`], the
/// machine's mark, and [`BUDGET_EVERY`], an observation site's, which the machine's own arming
/// and retiring (`set_armed`, `disarm`) leave alone.
pub use solstice_processor::{BUDGET_ALWAYS, BUDGET_EVERY};

/// One hot real address.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HotSite {
    /// Callouts left.  [`BUDGET_ALWAYS`] for a site the machine depends on; [`BUDGET_EVERY`]
    /// for an observation site that never goes quiet; a finite budget for one that goes
    /// quiet once spent.
    pub budget: u32,
    /// Executions, whether or not they called out.
    pub hits: u64,
}

/// Why a callout happened, one counter per test in [`CalloutLink::wants_callout`], charged to
/// the first test that fired, so the counters say which condition dominates the callouts.
#[derive(Debug, Default, Clone, Copy)]
pub struct CalloutWhy {
    pub trace_all: u64,
    pub deadline: u64,
    pub hot_prev: u64,
    pub hot_prev_hot: u64,
    pub ext_armed: u64,
    pub trace_r1: u64,
    pub hot_real: u64,
    pub hot_ea: u64,
}

impl CalloutWhy {
    pub fn total(&self) -> u64 {
        self.trace_all + self.deadline + self.ext_armed + self.hot_prev + self.hot_prev_hot
            + self.trace_r1
            + self.hot_real
            + self.hot_ea
    }
}

/// The hot EFFECTIVE addresses: a site per address, with a budget and a hit count as a real
/// site has.  `insert`, `contains` and `remove` keep the shape of the set this was, for the
/// callers that arm an address unbudgeted.
///
/// Every fetched instruction is looked up here once nothing earlier has called out, so the map
/// is fronted by a filter of 65,536 bits, one per hashed address: an address whose bit is clear
/// is not armed, and only the rare address whose bit is set pays the map's lookup.
#[derive(Clone, Default)]
pub struct EaSites {
    map: HashMap<u64, HotSite>,
    filter: Filter,
    /// Moves on every change to the set of addresses ([`CalloutLink::refresh_pages`]).
    gen: u64,
}

/// The armed addresses' bits ([`EaSites`]).
#[derive(Clone)]
struct Filter(Box<[u64; FILTER_WORDS]>);

const FILTER_WORDS: usize = 1024;

impl Default for Filter {
    fn default() -> Self {
        Filter(Box::new([0; FILTER_WORDS]))
    }
}

impl Filter {
    /// The word and the bit of `ea`: its word index, folded with the bits above.
    #[inline(always)]
    fn bit(ea: u64) -> (usize, u64) {
        let h = ((ea >> 2) ^ (ea >> 18) ^ (ea >> 34) ^ (ea >> 50)) as usize & (FILTER_WORDS * 64 - 1);
        (h >> 6, 1 << (h & 63))
    }

    #[inline(always)]
    fn may_hold(&self, ea: u64) -> bool {
        let (w, b) = Filter::bit(ea);
        self.0[w] & b != 0
    }

    fn set(&mut self, ea: u64) {
        let (w, b) = Filter::bit(ea);
        self.0[w] |= b;
    }

    /// Exactly the bits of `addresses`.
    fn rebuild<'a>(&mut self, addresses: impl Iterator<Item = &'a u64>) {
        self.0.fill(0);
        for ea in addresses {
            self.set(*ea);
        }
    }
}

impl std::fmt::Debug for EaSites {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("EaSites").field(&self.map).finish()
    }
}

impl EaSites {
    #[inline(always)]
    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    pub fn len(&self) -> usize {
        self.map.len()
    }

    pub fn contains(&self, ea: &u64) -> bool {
        self.map.contains_key(ea)
    }

    /// Arm `ea` with no budget (a site that never goes quiet).  True when it was not armed.
    pub fn insert(&mut self, ea: u64) -> bool {
        let fresh = !self.map.contains_key(&ea);
        self.map.entry(ea).or_insert(HotSite { budget: BUDGET_ALWAYS, hits: 0 }).budget = BUDGET_ALWAYS;
        self.filter.set(ea);
        self.gen += 1;
        fresh
    }

    /// Retire `ea`, whatever armed it.  True when it was armed.
    pub fn remove(&mut self, ea: &u64) -> bool {
        let was = self.map.remove(ea).is_some();
        self.filter.rebuild(self.map.keys());
        self.gen += 1;
        was
    }

    pub fn get(&self, ea: &u64) -> Option<&HotSite> {
        self.map.get(ea)
    }

    pub fn iter(&self) -> impl Iterator<Item = (&u64, &HotSite)> {
        self.map.iter()
    }

    /// Arm `ea` for observation with a finite budget.  A site armed with no budget stays so.
    pub fn arm_observed(&mut self, ea: u64, budget: u32) {
        let e = self.map.entry(ea).or_insert(HotSite { budget, hits: 0 });
        if e.budget != BUDGET_ALWAYS && budget > e.budget {
            e.budget = budget;
        }
        self.filter.set(ea);
        self.gen += 1;
    }

    /// Retire an observation site; a site armed with no budget stays.
    pub fn disarm_observed(&mut self, ea: u64) {
        if self.map.get(&ea).is_some_and(|s| s.budget != BUDGET_ALWAYS) {
            self.map.remove(&ea);
            self.filter.rebuild(self.map.keys());
            self.gen += 1;
        }
    }

    /// The instruction at `ea` was fetched: count it and say whether it still calls out.
    #[inline(always)]
    pub fn should_call(&mut self, ea: u64) -> bool {
        if !self.filter.may_hold(ea) {
            return false;
        }
        match self.map.get_mut(&ea) {
            None => false,
            Some(site) => site.take(),
        }
    }
}

impl HotSite {
    /// One execution: counted, and whether the budget still calls out (a finite one is spent;
    /// [`BUDGET_ALWAYS`] and [`BUDGET_EVERY`] never are).
    #[inline(always)]
    pub fn take(&mut self) -> bool {
        self.hits += 1;
        if self.budget >= BUDGET_EVERY {
            true
        } else if self.budget > 0 {
            self.budget -= 1;
            true
        } else {
            false
        }
    }
}

/// The host's callout conditions and the resume state between callouts.
#[derive(Clone, Debug)]
pub struct CalloutLink {
    /// Why each callout happened.
    pub why: CalloutWhy,
    /// Hot REAL addresses.
    pub hot: HashMap<u64, HotSite>,
    /// Hot EFFECTIVE addresses, for code whose frame is not stable: each with the budget and
    /// the hit count a real site has.
    pub hot_ea: EaSites,
    /// Call out at every instruction.
    pub trace_all: bool,
    /// Call out at every instruction whose `r1` lies in this 16 MB-aligned segment
    /// (0 = off).
    pub trace_r1_seg: u64,
    /// The step from which `trace_r1_seg` applies.
    pub trace_r1_from: u64,
    /// Call out at the next instruction (the host sets it after a hot one).
    pub hot_prev: bool,
    /// Call out when the step count reaches this.
    pub deadline: u64,
    /// Return at the next instruction boundary without executing it.
    pub stop_requested: bool,
    /// The host delivers the EXTERNAL line itself; the interpreter must not.
    ///
    /// A separate flag from the decrementer's, because the two asynchronous lines have
    /// different owners: the decrementer is self-contained, and the external line belongs to
    /// the interrupt-presentation controller.
    pub delivers_ext: bool,
    /// The host delivers the DECREMENTER itself; the interpreter must not.
    pub delivers_dec: bool,
    /// A source is waiting and the host wants the instruction where `MSR[EE]` lets it in --
    /// and ONLY that instruction.  The external line is level-sensitive and nothing says when
    /// a masked guest will unmask, so the interpreter, which reads the bit anyway, watches for
    /// it instead of the host polling every instruction.
    /// Shared with the embedder deliberately: the condition becomes false inside an MMIO
    /// handler (the guest's XIRR read accepting the source), and that runs with the CPU
    /// already borrowed, so the host cannot reach through the CPU to clear it there.  A
    /// wake-up condition must be clearable by whatever makes it false.
    pub ext_armed: std::rc::Rc<std::cell::Cell<bool>>,
    /// A callout has been made for the current instruction and it has not executed.
    pub(crate) resuming: bool,
    /// The effective address that callout was made for.
    pub(crate) callout_ea: u64,
    /// Which test made the last callout: the `CalloutWhy` field it was charged to.
    pub reason: &'static str,
    /// Moves on every change the methods here make to [`CalloutLink::hot`].
    sites_gen: u64,
    /// The pages that hold a hot effective address / a hot real address, as of `pages_key`:
    /// a fetch from a page in neither cannot call out for a site ([`CalloutLink::page_quiet`]).
    ea_pages: HashSet<u64>,
    real_pages: HashSet<u64>,
    /// The site sets the page indexes were built from: the two generations and the two sizes
    /// (the sizes catch an insert or a removal made to the public `hot` map directly, not a
    /// replacement that keeps its size; nothing outside the tests writes it directly).  `None`:
    /// build them.
    pages_key: Option<(u64, u64, usize, usize)>,
}

impl Default for CalloutLink {
    fn default() -> Self {
        CalloutLink {
            why: CalloutWhy::default(),
            hot: HashMap::new(),
            hot_ea: EaSites::default(),
            trace_all: false,
            trace_r1_seg: 0,
            trace_r1_from: 0,
            hot_prev: false,
            deadline: u64::MAX,
            stop_requested: false,
            delivers_ext: false,
            delivers_dec: false,
            ext_armed: std::rc::Rc::new(std::cell::Cell::new(false)),
            resuming: false,
            callout_ea: 0,
            reason: "",
            sites_gen: 0,
            ea_pages: HashSet::new(),
            real_pages: HashSet::new(),
            pages_key: None,
        }
    }
}

impl CalloutLink {
    /// The effective address of an instruction a callout was made for and that has not
    /// executed: the next run executes it without calling out again (and without counting it
    /// again).
    pub fn pending_callout(&self) -> Option<u64> {
        self.resuming.then_some(self.callout_ea)
    }

    /// The instruction a callout was made for will not execute (the PC was moved off it by the
    /// host): the next instruction at its address calls out and is counted afresh.  Returns
    /// whether one was pending.
    pub fn abandon_pending(&mut self) -> bool {
        std::mem::replace(&mut self.resuming, false)
    }

    /// A hot real address was fetched: count it and say whether it still calls out.
    #[inline(always)]
    pub fn hot_should_call(&mut self, real: u64) -> bool {
        match self.hot.get_mut(&real) {
            None => false,
            Some(site) => site.take(),
        }
    }

    /// Whether the instruction at effective address `pc` (real `real`) at `steps`, with
    /// stack pointer `r1`, must be called out before it executes.  The cheap tests come
    /// first so a run with nothing armed pays a branch, not a hash lookup.
    #[inline(always)]
    pub fn wants_callout(&mut self, steps: u64, pc: u64, real: u64, r1: u64, ee: bool) -> bool {
        // One counter per reason, charged to the FIRST test that fires, which is also the
        // cheapest.  The tests stay in cost order (cheap first) and the `||` chain still
        // short-circuits.
        if self.trace_all {
            self.why.trace_all += 1;
            self.reason = "trace_all";
            return true;
        }
        if steps >= self.deadline {
            self.why.deadline += 1;
            self.reason = "deadline";
            return true;
        }
        if self.ext_armed.get() && ee {
            self.why.ext_armed += 1;
            self.reason = "ext_armed";
            return true;
        }
        if self.hot_prev {
            // `hot_prev` is tested BEFORE the hot-address test, so a run of consecutive hot
            // instructions would all be charged here and `hot_real` would read far too low.
            // Split it: `hot_prev_hot` is an instruction that is hot in its own right and
            // would have called out anyway; `hot_prev` alone is the EXTRA callout the range
            // trackers need to see the LEAVE.  Only the second is a cost `hot_prev` causes.
            if self.hot.contains_key(&real) {
                self.why.hot_prev_hot += 1;
                self.reason = "hot_prev_hot";
            } else {
                self.why.hot_prev += 1;
                self.reason = "hot_prev";
            }
            return true;
        }
        if self.trace_r1_seg != 0
            && steps >= self.trace_r1_from
            && (r1 & 0xFFFF_FFFF_FF00_0000) == self.trace_r1_seg
        {
            self.why.trace_r1 += 1;
            self.reason = "trace_r1";
            return true;
        }
        if !self.hot.is_empty() && self.hot_should_call(real) {
            self.why.hot_real += 1;
            self.reason = "hot_real";
            return true;
        }
        if !self.hot_ea.is_empty() && self.hot_ea.should_call(pc) {
            self.why.hot_ea += 1;
            self.reason = "hot_ea";
            return true;
        }
        false
    }

    /// Bring the page indexes up to date with the site sets; `true` when they were rebuilt, so
    /// a page decided under the old ones ([`CalloutLink::page_quiet`]) must be decided again.
    /// The sets change only between runs (the host's own calls), so [`crate::Cpu::run`] asks
    /// once on entry.
    pub(crate) fn refresh_pages(&mut self) -> bool {
        let key = (self.sites_gen, self.hot_ea.gen, self.hot.len(), self.hot_ea.len());
        if self.pages_key == Some(key) {
            return false;
        }
        self.ea_pages = self.hot_ea.map.keys().map(|ea| ea >> 12).collect();
        self.real_pages = self.hot.keys().map(|r| r >> 12).collect();
        self.pages_key = Some(key);
        true
    }

    /// The page indexes are the site sets' (debug checks).
    pub(crate) fn pages_current(&self) -> bool {
        self.pages_key == Some((self.sites_gen, self.hot_ea.gen, self.hot.len(), self.hot_ea.len()))
    }

    /// No hot effective address on effective page `ea_page` and no hot real address on real
    /// page `real_page`: an instruction fetched there is no site, so [`CalloutLink::wants_callout`]
    /// can only answer for the tests that are not per address -- and counts nothing.
    #[inline]
    pub(crate) fn page_quiet(&self, ea_page: u64, real_page: u64) -> bool {
        (self.ea_pages.is_empty() || !self.ea_pages.contains(&ea_page))
            && (self.real_pages.is_empty() || !self.real_pages.contains(&real_page))
    }

    /// Arm `real` as a site the machine depends on.
    pub fn arm(&mut self, real: u64) {
        self.sites_gen += 1;
        self.hot.entry(real).or_insert(HotSite { budget: BUDGET_ALWAYS, hits: 0 }).budget = BUDGET_ALWAYS;
    }

    /// Arm `real` for observation with a finite budget.  A site already armed for the
    /// machine stays so.
    pub fn arm_observed(&mut self, real: u64, budget: u32) {
        self.sites_gen += 1;
        let e = self.hot.entry(real).or_insert(HotSite { budget, hits: 0 });
        if e.budget != BUDGET_ALWAYS && budget > e.budget {
            e.budget = budget;
        }
    }

    /// Replace the set of sites the machine depends on, keeping observation sites.
    pub fn set_armed(&mut self, reals: impl IntoIterator<Item = u64>) {
        self.sites_gen += 1;
        self.hot.retain(|_, s| s.budget != BUDGET_ALWAYS);
        for r in reals {
            self.arm(r);
        }
    }

    /// The real addresses held: the machine's own ([`BUDGET_ALWAYS`]) and the observers'.
    pub fn real_arms(&self) -> (usize, usize) {
        let machine = self.hot.values().filter(|s| s.budget == BUDGET_ALWAYS).count();
        (machine, self.hot.len() - machine)
    }

    /// Retire an observation site.  A site the machine depends on stays.
    pub fn disarm_observed(&mut self, real: u64) {
        self.sites_gen += 1;
        if self.hot.get(&real).is_some_and(|s| s.budget != BUDGET_ALWAYS) {
            self.hot.remove(&real);
        }
    }

    /// Retire a site the machine depended on.  An observation site at the same address
    /// belongs to the other arm and stays.
    pub fn disarm(&mut self, real: u64) {
        self.sites_gen += 1;
        if self.hot.get(&real).is_some_and(|s| s.budget == BUDGET_ALWAYS) {
            self.hot.remove(&real);
        }
    }
}


// -- the state file (`solstice_formats::state`)
solstice_formats::state_struct!(HotSite { budget, hits });
solstice_formats::state_struct!(CalloutWhy { trace_all, deadline, hot_prev, hot_prev_hot, ext_armed, trace_r1, hot_real, hot_ea });

impl solstice_formats::state::State for EaSites {
    fn put(&self, w: &mut solstice_formats::state::Writer) {
        self.map.put(w);
    }
    fn get(r: &mut solstice_formats::state::Reader) -> Result<Self, solstice_formats::state::StateError> {
        let map: HashMap<u64, HotSite> = r.get()?;
        let mut filter = Filter::default();
        filter.rebuild(map.keys());
        Ok(EaSites { map, filter, gen: 0 })
    }
}

/// The callout reasons `wants_callout` names, as the state file spells them.
const REASONS: [&str; 9] = ["", "trace_all", "deadline", "ext_armed", "hot_prev", "hot_prev_hot", "trace_r1", "hot_real", "hot_ea"];

/// The host link entire, the wake-up flag's value with it (the `Rc` it is shared through is the
/// machine's to keep: loading writes the value into the cell the processor already shares).
impl CalloutLink {
    pub fn save_state(&self, w: &mut solstice_formats::state::Writer) {
        use solstice_formats::state::State;
        self.why.put(w);
        self.hot.put(w);
        self.hot_ea.put(w);
        w.bool(self.trace_all);
        w.u64(self.trace_r1_seg);
        w.u64(self.trace_r1_from);
        w.bool(self.hot_prev);
        w.u64(self.deadline);
        w.bool(self.stop_requested);
        w.bool(self.delivers_ext);
        w.bool(self.delivers_dec);
        w.bool(self.ext_armed.get());
        w.bool(self.resuming);
        w.u64(self.callout_ea);
        w.u8(REASONS.iter().position(|r| *r == self.reason).unwrap_or(0) as u8);
    }

    pub fn load_state(&mut self, r: &mut solstice_formats::state::Reader) -> Result<(), solstice_formats::state::StateError> {
        self.why = r.get()?;
        self.hot = r.get()?;
        self.hot_ea = r.get()?;
        self.trace_all = r.bool()?;
        self.trace_r1_seg = r.u64()?;
        self.trace_r1_from = r.u64()?;
        self.hot_prev = r.bool()?;
        self.deadline = r.u64()?;
        self.stop_requested = r.bool()?;
        self.delivers_ext = r.bool()?;
        self.delivers_dec = r.bool()?;
        self.ext_armed.set(r.bool()?);
        self.resuming = r.bool()?;
        self.callout_ea = r.u64()?;
        let i = r.u8()? as usize;
        self.reason = REASONS.get(i).copied().ok_or_else(|| r.error("not a callout reason"))?;
        self.pages_key = None;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An observation site calls out while its budget lasts, then goes quiet, and its
    /// hits keep counting either way.
    #[test]
    fn an_observation_site_goes_quiet_but_keeps_counting() {
        let mut h = CalloutLink::default();
        h.arm_observed(0x1004, 2);
        assert!(h.hot_should_call(0x1004));
        assert!(h.hot_should_call(0x1004));
        assert!(!h.hot_should_call(0x1004));
        assert!(!h.hot_should_call(0x1004));
        assert_eq!(h.hot[&0x1004].hits, 4);
        h.arm(0x1008);
        for _ in 0..5 {
            assert!(h.hot_should_call(0x1008));
        }
        assert_eq!(h.hot[&0x1008].hits, 5);
        assert!(!h.hot_should_call(0x2000));
    }

    /// Replacing the machine's set keeps observation sites; disarming one arm leaves
    /// the other.
    #[test]
    fn the_two_arms_are_independent() {
        let mut h = CalloutLink::default();
        h.arm(0x10);
        h.arm_observed(0x20, 3);
        h.set_armed([0x30]);
        assert!(!h.hot.contains_key(&0x10));
        assert!(h.hot.contains_key(&0x20));
        assert!(h.hot.contains_key(&0x30));
        h.disarm(0x20);
        assert!(h.hot.contains_key(&0x20), "an observation site is not retired by disarm");
        h.disarm(0x30);
        assert!(!h.hot.contains_key(&0x30));
        h.arm(0x40);
        h.disarm_observed(0x40);
        assert!(h.hot.contains_key(&0x40), "a machine site is not retired by disarm_observed");
        h.disarm_observed(0x20);
        assert!(!h.hot.contains_key(&0x20));
    }

    /// The filter in front of the effective-address map never hides an armed address, and an
    /// address retired or never armed does not call out, whether or not its bit is shared; a
    /// state read back rebuilds it.
    #[test]
    fn the_ea_filter_hides_no_armed_address() {
        let mut s = EaSites::default();
        let armed: Vec<u64> = (0..300u64).map(|i| 0xFFFF_FFFF_8000_0000 + 0x1234 * i * 4).collect();
        for ea in &armed {
            s.insert(*ea);
        }
        assert!(armed.iter().all(|ea| s.should_call(*ea)));
        // an unarmed address sharing an armed one's bit: the map answers
        let (w, b) = Filter::bit(armed[0]);
        let twin = (0..1u64 << 24).map(|i| armed[0] + 4 * i + 4).find(|ea| Filter::bit(*ea) == (w, b) && !s.contains(ea)).unwrap();
        assert!(s.filter.may_hold(twin) && !s.should_call(twin));
        s.remove(&armed[0]);
        assert!(!s.should_call(armed[0]));
        assert!(armed[1..].iter().all(|ea| s.should_call(*ea)));
        let mut w = solstice_formats::state::Writer::new();
        solstice_formats::state::State::put(&s, &mut w);
        let bytes = w.into_bytes();
        let mut r = solstice_formats::state::Reader::new(&bytes, "test");
        let mut back: EaSites = solstice_formats::state::State::get(&mut r).unwrap();
        assert!(armed[1..].iter().all(|ea| back.should_call(*ea)) && !back.should_call(armed[0]));
    }

    /// An effective-address site has the budget and the hit count a real one has, and an
    /// unbudgeted arm (`insert`) is not taken by retiring an observation.
    #[test]
    fn an_ea_site_has_a_budget_and_hits() {
        let mut h = CalloutLink::default();
        h.hot_ea.arm_observed(0x8000_1000, 1);
        assert!(h.wants_callout(0, 0x8000_1000, 0x1000, 0, false));
        assert!(!h.wants_callout(1, 0x8000_1000, 0x1000, 0, false));
        assert_eq!(h.hot_ea.get(&0x8000_1000).map(|s| s.hits), Some(2));
        assert_eq!(h.why.hot_ea, 1);
        assert!(h.hot_ea.insert(0x8000_2000));
        h.hot_ea.disarm_observed(0x8000_2000);
        assert!(h.hot_ea.contains(&0x8000_2000));
        h.hot_ea.disarm_observed(0x8000_1000);
        assert!(!h.hot_ea.contains(&0x8000_1000));
        assert!(h.hot_ea.remove(&0x8000_2000));
        assert!(h.hot_ea.is_empty());
    }

    /// An observation site armed with `BUDGET_EVERY` is never spent, and the machine's own
    /// arming and retiring leave it, by real and by EA alike.
    #[test]
    fn an_every_budget_is_never_spent_and_stays_the_observers() {
        let mut h = CalloutLink::default();
        h.arm_observed(0x30, BUDGET_EVERY);
        h.hot_ea.arm_observed(0x8000_0030, BUDGET_EVERY);
        for i in 0..1000 {
            assert!(h.hot_should_call(0x30));
            assert!(h.hot_ea.should_call(0x8000_0030));
            assert_eq!(h.hot[&0x30].budget, BUDGET_EVERY, "spent at {i}");
        }
        assert_eq!(h.hot_ea.get(&0x8000_0030).map(|s| (s.budget, s.hits)), Some((BUDGET_EVERY, 1000)));
        h.set_armed([0x40]);
        h.disarm(0x30);
        assert_eq!(h.hot.get(&0x30).map(|s| s.budget), Some(BUDGET_EVERY), "the machine's arming does not take it");
        h.arm_observed(0x30, 5);
        assert_eq!(h.hot[&0x30].budget, BUDGET_EVERY, "a smaller budget does not lower it");
        h.disarm_observed(0x30);
        h.hot_ea.disarm_observed(0x8000_0030);
        assert!(!h.hot.contains_key(&0x30));
        assert!(h.hot_ea.is_empty());
    }
}
