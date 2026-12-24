//! How a site knows its own code.
//!
//! The environment acts at sites in the placed image -- the behaviours' and the I/O
//! declarations' -- and each site is one instruction the image placed at one real address.  A
//! real address is a frame at one moment: the system pages, and the frame that held the
//! instruction when it was placed may later hold another program's code, while the instruction
//! itself, paged back in, is in another frame.  So a site is armed only at the effective
//! addresses its instruction executes under (its object's forms, which follow the code to
//! whatever frame holds it, the untranslated form among them), never at the real it was placed
//! at: other code in that frame is not called out at all.  At one of its addresses it is
//! answered only for its own code -- privileged state, with the placed instruction word in the
//! frame it was fetched from.  Anything else there is not its own code: never answered, counted
//! per site, said once in the trace and listed at the end of the run.

use std::collections::HashMap;

/// The machine state register's problem-state bit.
pub const MSR_PR: u64 = 0x4000;

/// One site: its role, where the image placed it, the effective addresses it executes under
/// and the instruction word placed there.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Site {
    pub role: String,
    pub real: u64,
    pub forms: Vec<u64>,
    pub word: u32,
}

/// The code that was not a site's own, seen at one of its effective addresses: how often, and
/// the first time.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Foreign {
    pub hits: u64,
    /// (step, effective address, real it was fetched from, word, problem state) of the first.
    pub first: Option<(u64, u64, u64, Option<u32>, bool)>,
    /// The last (step, effective address) counted: one instruction is counted once, however
    /// many of the system's paths look at it.
    last: Option<(u64, u64)>,
}

/// The sites of one placed image.
#[derive(Clone, Debug, Default)]
pub struct Sites {
    sites: Vec<Site>,
    by_ea: HashMap<u64, usize>,
    foreign: Vec<Foreign>,
}

impl Sites {
    pub fn new(sites: Vec<Site>) -> Sites {
        let mut by_ea = HashMap::new();
        for (i, s) in sites.iter().enumerate() {
            for ea in &s.forms {
                by_ea.insert(*ea, i);
            }
        }
        let foreign = vec![Foreign::default(); sites.len()];
        Sites { sites, by_ea, foreign }
    }

    pub fn site(&self, i: usize) -> &Site {
        &self.sites[i]
    }

    pub fn len(&self) -> usize {
        self.sites.len()
    }

    pub fn is_empty(&self) -> bool {
        self.sites.is_empty()
    }

    /// The site whose effective address `ea` is: the code wherever its frame is.  Whatever
    /// executes in the frame a site was placed in, at an address of its own, is no site's.
    pub fn lookup(&self, ea: u64) -> Option<usize> {
        self.by_ea.get(&ea).copied()
    }

    /// Is `ea` one of a site's effective addresses?
    pub fn is_site_ea(&self, ea: u64) -> bool {
        self.by_ea.contains_key(&ea)
    }

    /// Every effective address a site executes under, for the processor's callout filter.
    pub fn effective_addresses(&self) -> impl Iterator<Item = u64> + '_ {
        self.sites.iter().flat_map(|s| s.forms.iter().copied())
    }

    /// The real address each site was placed at: what the image put where, for an observer to
    /// tell the machine's own instructions from its own.  Never armed.
    pub fn placed_reals(&self) -> impl Iterator<Item = u64> + '_ {
        self.sites.iter().map(|s| s.real)
    }

    /// Is the instruction at `ea` -- executed with machine state `msr`, its word in the frame
    /// it was fetched from `word` -- site `i`'s own code?
    pub fn own(&self, i: usize, ea: u64, msr: u64, word: Option<u32>) -> bool {
        let s = &self.sites[i];
        s.forms.contains(&ea) && msr & MSR_PR == 0 && word == Some(s.word)
    }

    /// Count foreign code at site `i` (at one of its addresses, not its own code); true when it
    /// is the first the site has seen.
    pub fn note_foreign(&mut self, i: usize, step: u64, ea: u64, real: u64, word: Option<u32>, msr: u64) -> bool {
        let f = &mut self.foreign[i];
        if f.last == Some((step, ea)) {
            return false;
        }
        f.last = Some((step, ea));
        f.hits += 1;
        if f.first.is_none() {
            f.first = Some((step, ea, real, word, msr & MSR_PR != 0));
            return true;
        }
        false
    }

    pub fn foreign(&self, i: usize) -> &Foreign {
        &self.foreign[i]
    }

    /// The foreign code seen, at every site.
    pub fn foreign_total(&self) -> u64 {
        self.foreign.iter().map(|f| f.hits).sum()
    }

    /// The line said the first time a site sees foreign code.
    pub fn foreign_line(&self, i: usize) -> String {
        let s = &self.sites[i];
        let Some((step, ea, real, word, problem)) = self.foreign[i].first else { return String::new() };
        format!(
            "-- FOREIGN CODE at the site {}: its EA {ea:#x}, fetched from real {real:#x}, in {} state, word {} where the image \
             placed {:08x} -- not answered, and counted from here  step {step}",
            s.role,
            if problem { "problem" } else { "privileged" },
            shown(word),
            s.word
        )
    }

    /// The operator's event the first time a site sees foreign code.
    pub fn foreign_event(&self, i: usize) -> String {
        let s = &self.sites[i];
        let Some((step, ea, _, word, problem)) = self.foreign[i].first else { return String::new() };
        format!(
            "FOREIGN CODE at the site {} at step {step}: its EA {ea:#x} executed in {} state, word {} where the image placed \
             {:08x}.  The site does not answer it.",
            s.role,
            if problem { "problem" } else { "privileged" },
            shown(word),
            s.word
        )
    }

    /// The end-of-run lines: the sites, and the foreign code each saw.
    pub fn report_lines(&self) -> Vec<String> {
        let n = self.foreign_total();
        let sites = self.foreign.iter().filter(|f| f.hits != 0).count();
        let mut out = vec![if n == 0 {
            format!(
                "-- SITES: {} site(s) of the image, armed at their effective addresses and answered only for their own \
                 code (privileged state, the placed word); foreign code at a site: none",
                self.sites.len()
            )
        } else {
            format!(
                "-- SITES: FOREIGN CODE AT {sites} OF THE IMAGE'S {} SITE(S), x{n} in all: a site's own effective address \
                 in problem state or with another word than the image placed; none of it was answered",
                self.sites.len()
            )
        }];
        for (i, s) in self.sites.iter().enumerate() {
            let f = &self.foreign[i];
            if f.hits == 0 {
                continue;
            }
            let (step, ea, real, _, problem) = f.first.unwrap_or_default();
            out.push(format!(
                "   {:<34} placed at real {:#x}: foreign code x{} (first at step {step}: EA {ea:#x}, real {real:#x}, {} state)",
                s.role,
                s.real,
                f.hits,
                if problem { "problem" } else { "privileged" }
            ));
        }
        out
    }
}

/// An instruction word as read, or why it is not shown.
fn shown(word: Option<u32>) -> String {
    word.map_or("unreadable".to_string(), |w| format!("{w:08x}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sites() -> Sites {
        Sites::new(vec![
            Site { role: "a.resident".into(), real: 0x7a75a4, forms: vec![0xFFFF_FFFF_807A_75A4, 0x807A_75A4], word: 0x3803_0000 },
            Site { role: "b.paged".into(), real: 0x11c_5814, forms: vec![0xFFFF_FFFF_F21C_6814], word: 0xe8c3_0010 },
        ])
    }

    #[test]
    fn a_site_is_found_by_its_effective_address_wherever_its_frame_is_and_never_by_its_placed_real() {
        let s = sites();
        assert_eq!(s.lookup(0xFFFF_FFFF_F21C_6814), Some(1), "the code, in whatever frame");
        assert_eq!(s.lookup(0x2ABC_03EC_2B00_4814), None, "another program, in the frame the site was placed in");
        assert_eq!(s.lookup(0x11c_5814), None, "the placed real is not one of its addresses");
        assert!(s.is_site_ea(0x807A_75A4) && !s.is_site_ea(0x11c_5814));
        assert_eq!(s.effective_addresses().count(), 3);
        assert_eq!(s.placed_reals().collect::<Vec<_>>(), vec![0x7a75a4, 0x11c_5814]);
    }

    #[test]
    fn only_the_sites_own_code_is_its_own() {
        let s = sites();
        let lic = 0x8000_0000_0000_1032;
        // its own: one of its effective addresses, privileged, the placed word -- in any frame
        assert!(s.own(1, 0xFFFF_FFFF_F21C_6814, lic, Some(0xe8c3_0010)));
        // another program in the frame: its own address, problem state, its own word
        assert!(!s.own(1, 0x2ABC_03EC_2B00_4814, 0xC000_0000_0000_D932, Some(0x8301_02b8)));
        // any one of the three tests failing is enough
        assert!(!s.own(1, 0x2ABC_03EC_2B00_4814, lic, Some(0xe8c3_0010)), "not one of its addresses");
        assert!(!s.own(1, 0xFFFF_FFFF_F21C_6814, lic | MSR_PR, Some(0xe8c3_0010)), "problem state");
        assert!(!s.own(1, 0xFFFF_FFFF_F21C_6814, lic, Some(0x6000_0000)), "another word");
        assert!(!s.own(1, 0xFFFF_FFFF_F21C_6814, lic, None), "an unreadable word");
    }

    /// Foreign code: at one of the site's own effective addresses, but another program's word
    /// in problem state.
    #[test]
    fn foreign_code_is_counted_per_site_once_an_instruction_and_said_once() {
        let mut s = sites();
        let (ea, real, word) = (0xFFFF_FFFF_F21C_6814, 0x340_0814, Some(0x8301_02b8));
        assert!(s.note_foreign(1, 100, ea, real, word, MSR_PR));
        assert!(!s.note_foreign(1, 100, ea, real, word, MSR_PR), "the same instruction");
        assert!(!s.note_foreign(1, 250, ea, real, word, MSR_PR));
        assert_eq!((s.foreign(1).hits, s.foreign(0).hits, s.foreign_total()), (2, 0, 2));
        assert_eq!(
            s.foreign_line(1),
            "-- FOREIGN CODE at the site b.paged: its EA 0xfffffffff21c6814, fetched from real 0x3400814, in problem \
             state, word 830102b8 where the image placed e8c30010 -- not answered, and counted from here  step 100"
        );
        let report = s.report_lines();
        assert_eq!(report.len(), 2);
        assert!(report[0].starts_with("-- SITES: FOREIGN CODE AT 1 OF THE IMAGE'S 2 SITE(S), x2 in all"), "{}", report[0]);
        assert!(report[1].contains("b.paged") && report[1].contains("foreign code x2 (first at step 100"), "{}", report[1]);
        assert_eq!(
            s.foreign_event(1),
            "FOREIGN CODE at the site b.paged at step 100: its EA 0xfffffffff21c6814 executed in problem state, word \
             830102b8 where the image placed e8c30010.  The site does not answer it."
        );
        let none = sites().report_lines();
        assert_eq!(none.len(), 1, "a run with none lists no site");
        assert!(none[0].ends_with("foreign code at a site: none"), "{}", none[0]);
    }
}
