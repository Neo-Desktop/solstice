//! The System/38's operator/service panel: its controls and its lights, as an S/38 run holds
//! them.  The sources are the Operator's Guide (SC21-7735-03 chapter 1: the lights p.1-2..1-3,
//! the controls p.1-4..1-7, the rotary switches p.1-8 ff., the settings Load alone activates
//! p.1-17 ff.), the Problem Determination Guide (SC21-7876-6: the panel's figure and the light
//! charts p.1-6 and p.1-20..1-33, the switches' positions p.1-68) and SC21-9037-03 chapter 9
//! (p.9-7: the check stop, and the SCA showing the processor's state on the panel's lights).
//!
//! **The controls.**  Power On; Load; two sixteen-position multifunction rotary switches, which
//! select what Load does ([`LEFT`], [`RIGHT`]; "Setting the rotary switches does not, by
//! itself, cause any action", p.1-8); behind the front cover the maintenance mode switch (the
//! PDG's code 191B: "set for service mode, but the maintenance mode switch is off").  Power On
//! starts the IMPL the switches select (an IMPL when both are 0 Normal); with the power on it
//! is ignored and Load performs the switches' function, and Load is ignored with both at 0
//! Normal (p.1-5, p.1-8).  The Auto-IMPL switch ([`S38Panel::auto_impl`], the Auto-IMPL
//! feature's: p.1-6, p.8-16; GA21-9800 §2.7) lets the system IMPL by itself when the power
//! returns after an interruption, unless the machine has disabled it since its last IMPL.  The
//! optional Power Key Lock (it only disables Power On, p.1-7) and the optional alarm's Attention
//! light are not modelled.  There is no
//! keylock, no function display and no increment or decrement button: the AS/400 panel's
//! functions 01-99 have no counterpart here.
//!
//! **The lights** are the SCA's ([`Lights`]: Control Supply; Power, Thermal, SCA and Machine
//! Check; Run, I/O, Manual; the sixteen condition indicators, read as a four-hex-digit
//! indicator code).  The trace shows them as a `PANEL|` line when one other than Run and I/O changes
//! (those two move with every look), an `INDICATOR` event names a new indicator code, and the
//! front panel's wire carries them all as the `s38` fact ([`S38Panel::fact`]).  Two settings
//! are the panel's own and show on its lights over the machine's until a rotary switch moves
//! ([`PanelTest`]): the Lamp Test (3B) and Present Fault/Search (38).

pub use solstice_machine_impi::s38::Lights;

use crate::config::RotarySwitches;

/// The left rotary switch's positions, 0-F (SC21-7735-03 p.1-8 ff., PDG p.1-68; E is unnamed).
pub const LEFT: [&str; 16] = [
    "Normal",
    "Alt IMPL Abbr",
    "Alt IMPL",
    "Enable",
    "IMPL Abbr",
    "IMPL",
    "CPU Stop",
    "CPU Start",
    "Save/Restore",
    "Dump MS",
    "IOC1 Insn Step",
    "IOC1 Adr Stop",
    "CPU Request",
    "Status Display",
    "",
    "Reset SCA",
];

/// The right rotary switch's positions, 0-F (SC21-7735-03 p.1-8 ff., PDG p.1-68; C is unnamed).
pub const RIGHT: [&str; 16] = [
    "Normal",
    "Options",
    "AIPL",
    "Stop",
    "Force Pwr Off",
    "Routine Stop",
    "Loop",
    "Continue",
    "Present Fault/Search",
    "Previous Fault",
    "Cable Test",
    "Lamp Test",
    "",
    "Console Diag",
    "No Retry",
    "CPU Diag",
];

/// The left switch's CPU Stop and CPU Start, which Load alone activates (SC21-7735-03 p.1-17:
/// "processing proceeds to an interruptible point and stops"; "processing that was previously
/// stopped is resumed"; PDG p.1-27, p.1-31).
pub const CPU_STOP: u8 = 6;
pub const CPU_START: u8 = 7;
/// The left rotary switch's 8 Save/Restore: with the right switch at 0 Normal, Load is Eject
/// Diskette (SC21-7735-03 p.1-18, p.3-17).
pub const SAVE_RESTORE: u8 = 8;
/// The left rotary switch's 9 Dump MS, which with the right switch at C is the rotary switch
/// shutdown: the SCA asks the microcode to bring the machine to an MI boundary and power it off
/// (indicators 3F05, then 080B).  `#RMINIT` starts the task that does it (`#RMMIBDY`) only when the
/// halfword at CAT +1AC is X'9000' or more; an installed system holds X'2000', so the request would
/// be taken and never acted on.  The likely reason is that the field marks a 5382 system unit (the
/// machine check handlers use the same test for the 5382 logout layout), but what writes it is not
/// known.
pub const DUMP_MS: u8 = 9;
/// The right rotary switch's position for the rotary switch shutdown.
pub const ROTARY_SHUTDOWN: u8 = 0xC;

/// The left switch's Enable, which with Load performs the right switch's function, and the
/// right switch's Force Pwr Off (SC21-7735-03 p.1-18: the system is powered down at once,
/// whatever jobs are running; a setting the operator may use, so the maintenance mode switch
/// plays no part).
pub const ENABLE: u8 = 3;
pub const FORCE_PWR_OFF: u8 = 4;

/// The right switch's Lamp Test: with Enable on the left, Load lights every light of the panel
/// until a rotary switch is moved to another position.  It needs the control supply only, so
/// it works with the system's power off (SC21-7735-03 p.1-20).
pub const LAMP_TEST: u8 = 0xB;

/// Whether Load at these switches is the Lamp Test: left 3 Enable, right B Lamp Test.
pub fn lamp_test(s: &RotarySwitches) -> bool {
    s.left == ENABLE && s.right == LAMP_TEST
}

/// The right switch's Present Fault/Search: with Enable on the left, Load shows on condition
/// indicators 10-15 the highest-priority fault the power controller recorded, then the next at
/// each Load; "When all faults have been indicated, all of the condition indicators numbered 10
/// to 15 come on", until a rotary switch moves.  It needs the control supply only, so it works
/// with the system's power off (SC21-7735-03 p.1-18).  Nothing here records a power fault, so
/// the first Load has shown them all.
pub const PRESENT_FAULT_SEARCH: u8 = 8;

/// Whether Load at these switches is Present Fault/Search: left 3 Enable, right 8.
pub fn fault_search(s: &RotarySwitches) -> bool {
    s.left == ENABLE && s.right == PRESENT_FAULT_SEARCH
}

/// Condition indicators 10-15 (light 0 is the code's high-order bit): every power fault shown.
pub const ALL_FAULTS_SHOWN: u16 = 0x003F;

/// A test the panel itself shows on its lights, over what the machine sets, until a rotary
/// switch moves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PanelTest {
    /// The Lamp Test: every light lit.
    Lamp,
    /// Present Fault/Search, every fault shown: condition indicators 10-15 lit, 0-9 dark; the
    /// other lights are the machine's.
    FaultSearch,
}

impl PanelTest {
    /// The test's name in the operator's line.
    pub fn name(self) -> &'static str {
        match self {
            PanelTest::Lamp => "the lamp test",
            PanelTest::FaultSearch => "the fault search",
        }
    }
}

/// Every light lit, as the Lamp Test shows them.
pub const ALL_LIT: Lights =
    Lights { control_supply: true, power_check: true, thermal_check: true, sca_check: true, machine_check: true, run: true, io: true, manual: true, indicator: 0xFFFF };

/// The right switch's position C, which the panel does not name: an IMPL with the switch there
/// asks the machine for the address regeneration routine (PDG SC21-7876 p.1-67, indicator code
/// 0911's procedure: the left switch at an IMPL, the right at C, Load).  The switch only asks.
/// The VMC reads it with the rest of the SCA's command X'12' and runs the routine when more
/// than four fifths of the permanent addresses are used; below that the IPL is the normal one.
pub const ADDRESS_REGENERATION: u8 = 0xC;

/// Whether an IMPL at these switches asks for the address regeneration: the right switch at C.
pub fn asks_address_regeneration(s: &RotarySwitches) -> bool {
    s.right == ADDRESS_REGENERATION
}

/// A switch position's name, or `(unnamed)`.
pub fn position_name(names: &[&'static str; 16], n: u8) -> &'static str {
    match names[usize::from(n & 0xF)] {
        "" => "(unnamed)",
        name => name,
    }
}

/// The lit lights' names, in the panel's order (Run and I/O left out when `activity` is false).
pub fn lit_names(l: &Lights, activity: bool) -> Vec<&'static str> {
    let all = [
        (l.control_supply, "Control Supply"),
        (l.power_check, "Power Check"),
        (l.thermal_check, "Thermal Check"),
        (l.sca_check, "SCA Check"),
        (l.machine_check, "Machine Check"),
        (l.run && activity, "Run"),
        (l.io && activity, "I/O"),
        (l.manual, "Manual"),
    ];
    all.into_iter().filter(|(on, _)| *on).map(|(_, n)| n).collect()
}

/// The condition indicators as the panel groups them, four to a group, light 0 first: `0000 1000
/// 0010 0001` for 0821.
pub fn numbered_text(code: u16) -> String {
    let bits = format!("{code:016b}");
    bits.as_bytes().chunks(4).map(|c| std::str::from_utf8(c).unwrap_or("")).collect::<Vec<_>>().join(" ")
}

/// What Load asks of the machine ([`S38Panel::load`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Load {
    /// Nothing more: the panel did it, and this is what to say.
    Said(String),
    /// The processor stops where it stands and the IMPL the left switch names starts.
    Impl,
    /// Eject Diskette: the system reset (the panel holds it from here), main storage to clear
    /// and the diskette in the drive station to return.
    EjectDiskette,
    /// Force Pwr Off: the system's power to remove where it stands.
    PowerOff,
}

/// What a look at the lights found to say.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Looked {
    /// The `PANEL|` line, when a light other than Run and I/O changed.
    pub line: Option<String>,
    /// The new indicator code, when the condition indicators changed to one (zero is none).
    pub indicator: Option<u16>,
}

/// The panel as a run holds it: the switches, whether the system has power, whether CPU Stop
/// holds the processor, whether the system was reset and waits for an IMPL, the lights last
/// read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct S38Panel {
    pub switches: RotarySwitches,
    pub power: bool,
    pub cpu_stop: bool,
    /// Eject Diskette reset the system: main storage is cleared and nothing runs until an IMPL
    /// (CPU Start does not resume it).
    pub reset: bool,
    pub lights: Lights,
    /// A test the panel shows over `lights` (the Lamp Test, Present Fault/Search), until a
    /// rotary switch turns.
    pub test: Option<PanelTest>,
    /// The Auto-IMPL switch: on, the system IMPLs by itself when the power returns after an
    /// interruption ([`S38Panel::interrupted`]).  The operator's; a run starts with it off.
    pub auto_impl: bool,
    /// The machine's Auto-IMPL function: enabled at each IMPL, disabled by the machine when the
    /// switch is turned off, at a power down by PWRDWNSYS (RESTART(*NO): this machine has no
    /// auxiliary power), by the rotary switches' Force Pwr Off or by the operator's power off,
    /// and when it detects a hardware failure (the check stop) (SC21-7735-03 p.1-6).
    pub auto_impl_enabled: bool,
    /// The IMPL to come is the Auto-IMPL: the SCA's read of the switches says so.
    pub auto_impl_pending: bool,
    /// The lights the trace last showed (Run and I/O aside).
    traced: Lights,
}

impl S38Panel {
    /// The panel with the switches at `switches`, the power off and every light dark.
    pub fn new(switches: RotarySwitches) -> S38Panel {
        S38Panel { switches, power: false, cpu_stop: false, reset: false, lights: Lights::default(), test: None, auto_impl: false, auto_impl_enabled: false, auto_impl_pending: false, traced: Lights::default() }

    }

    /// The Auto-IMPL switch set: turned off, the machine's Auto-IMPL function is disabled with it.
    pub fn set_auto_impl(&mut self, on: bool) {
        self.auto_impl = on;
        if !on {
            self.auto_impl_enabled = false;
        }
    }

    /// The utility power interrupted and back: whether the Auto-IMPL follows (the switch on, and
    /// the function enabled), which the next IMPL is then marked as.  Either way the function
    /// is spent until that IMPL enables it again.
    pub fn interrupted(&mut self) -> bool {
        let auto = self.auto_impl && self.auto_impl_enabled;
        self.auto_impl_enabled = false;
        self.auto_impl_pending = auto;
        auto
    }

    /// An IPL begins: whether it is the Auto-IMPL (then no longer pending).  The mark is taken
    /// here, before anything can refuse the IPL, so an IPL that ends before its IMPL starts
    /// (an image or media error) does not leave it for the operator's next IMPL.
    pub fn ipl_begins(&mut self) -> bool {
        std::mem::take(&mut self.auto_impl_pending)
    }

    /// An IMPL starts: the Auto-IMPL function is enabled.
    pub fn impl_starts(&mut self) {
        self.auto_impl_enabled = true;
    }

    /// The panel holds the processor: CPU Stop, or the reset Eject Diskette left it in.
    pub fn held(&self) -> bool {
        self.cpu_stop || self.reset
    }

    /// The panel's part of a snapshot (`S38R`): the rotary switches, CPU Stop, the reset Eject
    /// Diskette left, and the machine's Auto-IMPL function, which the IMPL enables and a resume
    /// (no IMPL) would otherwise lose.  The Auto-IMPL switch is the operator's and a run starts
    /// with it off; an Auto-IMPL pending stands only while the power is off, when no snapshot is
    /// taken.  The power, the lights and a panel test are not state: the resume runs, and looks
    /// again.
    pub fn save_state(&self, w: &mut solstice_formats::state::Writer) {
        w.u8(self.switches.left);
        w.u8(self.switches.right);
        w.bool(self.switches.maintenance);
        w.bool(self.cpu_stop);
        w.bool(self.reset);
        w.bool(self.auto_impl_enabled);
    }

    /// The state [`S38Panel::save_state`] wrote.
    pub fn load_state(&mut self, r: &mut solstice_formats::state::Reader) -> Result<(), solstice_formats::state::StateError> {
        self.switches = RotarySwitches { left: r.u8()?, right: r.u8()?, maintenance: r.bool()? };
        self.cpu_stop = r.bool()?;
        self.reset = r.bool()?;
        self.auto_impl_enabled = r.bool()?;
        Ok(())
    }

    /// The left switch in words: `left 6 (CPU Stop)`.
    pub fn left_text(&self) -> String {
        format!("left {:X} ({})", self.switches.left, position_name(&LEFT, self.switches.left))
    }

    /// Load pressed with the power on and the switches off 0 Normal: what the panel itself does
    /// of it (CPU Stop and CPU Start, the reset's hold), and what is left for the machine.  A
    /// setting that is not modelled is refused, in words.
    pub fn load(&mut self) -> Result<Load, String> {
        let (s, named) = (self.switches, self.left_text());
        match s.left {
            // whatever state the system stands in, the reset's hold included
            ENABLE if s.right == FORCE_PWR_OFF => Ok(Load::PowerOff),
            // the reset leaves nothing to stop or to start: only an IMPL follows it
            CPU_STOP | CPU_START if self.reset => {
                Err(format!("Load, {named}: the system was reset by Eject Diskette and its main storage cleared: Load at an IMPL position (5 IMPL) starts it"))
            }
            CPU_STOP if self.cpu_stop => Ok(Load::Said(format!("Load, {named}: processing is stopped already"))),
            CPU_STOP => {
                self.cpu_stop = true;
                Ok(Load::Said(format!("Load, {named}: processing stops (Manual on, Run off)")))
            }
            CPU_START if !self.cpu_stop => Ok(Load::Said(format!("Load, {named}: processing is not stopped"))),
            CPU_START => {
                self.cpu_stop = false;
                Ok(Load::Said(format!("Load, {named}: processing resumes")))
            }
            1 | 2 | 4 | 5 => Ok(Load::Impl),
            DUMP_MS if s.right == ROTARY_SHUTDOWN => Err(format!("Load, {named}, right C: the rotary switch shutdown: the microcode on this disk does not start the task that acts on it, likely because the function belongs to the 5382 system unit (end CPF with PWRDWNSYS)")),
            SAVE_RESTORE if s.right != 0 => Err(format!("Load, {named}, right {:X}: not modelled (Eject Diskette is left 8, right 0 Normal)", s.right)),
            SAVE_RESTORE if self.reset => Ok(Load::Said(format!("Load, {named}: Eject Diskette: the system is reset already (Load at an IMPL position starts it)"))),
            SAVE_RESTORE => {
                self.reset = true;
                self.cpu_stop = false;
                Ok(Load::EjectDiskette)
            }
            _ => Err(format!("Load, {named}: not modelled (CPU Stop, CPU Start, Eject Diskette, Force Pwr Off and the IMPLs are)")),
        }
    }

    /// The switches in words: `left 5 (IMPL), right 0 (Normal), maintenance mode off`.
    pub fn switches_text(&self) -> String {
        let s = self.switches;
        format!(
            "left {:X} ({}), right {:X} ({}), maintenance mode {}",
            s.left,
            position_name(&LEFT, s.left),
            s.right,
            position_name(&RIGHT, s.right),
            if s.maintenance { "on" } else { "off" }
        )
    }

    /// The lights the panel shows: every one under the Lamp Test, the machine's with indicators
    /// 10-15 alone under Present Fault/Search, else those last read.
    pub fn shown(&self) -> Lights {
        match self.test {
            Some(PanelTest::Lamp) => ALL_LIT,
            Some(PanelTest::FaultSearch) => Lights { indicator: ALL_FAULTS_SHOWN, ..self.lights },
            None => self.lights,
        }
    }

    /// The rotary switches and the maintenance mode switch set, each where one is given.
    /// The test that ended, if one did: a rotary switch moved to another position ends it.
    pub fn set_switches(&mut self, left: Option<u8>, right: Option<u8>, maintenance: Option<bool>) -> Option<PanelTest> {
        let before = self.switches;
        let s = &mut self.switches;
        s.left = left.unwrap_or(s.left);
        s.right = right.unwrap_or(s.right);
        s.maintenance = maintenance.unwrap_or(s.maintenance);
        if (s.left, s.right) == (before.left, before.right) {
            return None;
        }
        self.test.take()
    }

    /// The lights as read at `step`: kept, and what changed said.  Under a panel test they are
    /// kept and nothing is said: the panel shows the test, and the operator's line has said so.
    pub fn look(&mut self, step: u64, lights: Lights) -> Looked {
        self.lights = lights;
        // the check stop is a hardware failure detected: the machine disables the Auto-IMPL
        if lights.machine_check {
            self.auto_impl_enabled = false;
        }
        if self.test.is_some() {
            return Looked::default();
        }
        let quiet = |l: Lights| Lights { run: false, io: false, ..l };
        if quiet(lights) == quiet(self.traced) {
            return Looked::default();
        }
        let indicator = (lights.indicator != self.traced.indicator && lights.indicator != 0).then_some(lights.indicator);
        self.traced = lights;
        Looked { line: Some(self.panel_line(step)), indicator }
    }

    /// The system's power gone: every light dark but Control Supply, CPU Stop released.  The
    /// Auto-IMPL switch stays where it is.
    pub fn dark(&mut self) {
        self.power = false;
        self.cpu_stop = false;
        self.reset = false;
        self.lights = Lights { control_supply: true, ..Lights::default() };
    }

    /// The trace's line: `PANEL| step N  lights 0821 [0000 1000 0010 0001]  Control Supply,
    /// Machine Check, Manual`.
    pub fn panel_line(&self, step: u64) -> String {
        let l = self.shown();
        let lit = lit_names(&l, false);
        format!(
            "PANEL| step {step:<10} lights {:04X} [{}]  {}",
            l.indicator,
            numbered_text(l.indicator),
            if lit.is_empty() { "(dark)".to_string() } else { lit.join(", ") }
        )
    }

    /// The panel as the front panel's wire carries it ([`crate::panel_feed::line_s38`]).
    pub fn fact(&self) -> String {
        let l = self.shown();
        let checks: Vec<&str> = [(l.power_check, "power"), (l.thermal_check, "thermal"), (l.sca_check, "sca"), (l.machine_check, "machine")]
            .into_iter()
            .filter(|(on, _)| *on)
            .map(|(_, n)| n)
            .collect();
        crate::panel_feed::line_s38(&crate::panel_feed::S38Line {
            left: self.switches.left,
            right: self.switches.right,
            maintenance: self.switches.maintenance,
            auto_impl: self.auto_impl,
            power: self.power,
            checks: checks.join(","),
            indicator: l.indicator,
            manual: l.manual,
            run: l.run,
            io: l.io,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(digits: &str) -> S38Panel {
        S38Panel::new(digits.parse().unwrap())
    }

    /// Load at 8 Save/Restore, 0 Normal is Eject Diskette: the system is reset, and nothing but
    /// an IMPL (or the power's removal) follows it.
    #[test]
    fn eject_diskette_resets_the_system_until_an_impl() {
        let mut p = at("80");
        p.power = true;
        assert_eq!(p.load(), Ok(Load::EjectDiskette));
        assert!(p.reset && p.held(), "the panel holds the processor");
        // pressed again: nothing more to reset
        assert!(matches!(p.load(), Ok(Load::Said(s)) if s.contains("reset already")));
        // CPU Start does not resume a reset system, and CPU Stop has nothing to stop
        for left in [CPU_START, CPU_STOP] {
            p.switches.left = left;
            let why = p.load().unwrap_err();
            assert!(why.contains("reset by Eject Diskette") && why.contains("IMPL"), "{why}");
            assert!(p.reset && !p.cpu_stop);
        }
        // an IMPL position is the way out; the IMPL's power-on sequence, or the power's removal, ends the hold
        p.switches.left = 5;
        assert_eq!(p.load(), Ok(Load::Impl));
        p.dark();
        assert!(!p.reset && !p.held());
        // a CPU Stop standing when the system is reset is the reset's from then on
        let mut p = at("60");
        assert!(matches!(p.load(), Ok(Load::Said(_))) && p.cpu_stop);
        p.switches.left = SAVE_RESTORE;
        assert_eq!(p.load(), Ok(Load::EjectDiskette));
        assert!(p.reset && !p.cpu_stop);
        // off 0 Normal the right switch makes it a setting the guide does not give: refused, nothing reset
        let mut p = at("82");
        let why = p.load().unwrap_err();
        assert!(why.contains("right 2") && why.contains("left 8, right 0 Normal"), "{why}");
        assert!(!p.reset);
        // the rotary switch shutdown is refused by name: the microcode does not start the task for it
        let mut p = at("9C");
        p.power = true;
        let why = p.load().unwrap_err();
        assert!(why.contains("rotary switch shutdown") && why.contains("does not start the task") && why.contains("PWRDWNSYS"), "{why}");
        assert!(!p.reset && !p.cpu_stop && !p.held(), "nothing is stopped");
        // the settings beside it are as they were
        assert!(at("90").load().unwrap_err().contains("not modelled"));
        assert_eq!(at("20").load(), Ok(Load::Impl));
        let mut p = at("70");
        assert!(matches!(p.load(), Ok(Load::Said(s)) if s.contains("not stopped")));
    }

    #[test]
    fn the_switches_are_named_as_the_pdg_names_them() {
        assert_eq!(at("50").switches_text(), "left 5 (IMPL), right 0 (Normal), maintenance mode off");
        assert_eq!(at("2BM").switches_text(), "left 2 (Alt IMPL), right B (Lamp Test), maintenance mode on");
        assert_eq!(at("EC").switches_text(), "left E ((unnamed)), right C ((unnamed)), maintenance mode off");
        assert_eq!((LEFT[CPU_STOP as usize], LEFT[CPU_START as usize], RIGHT[2]), ("CPU Stop", "CPU Start", "AIPL"));
    }

    #[test]
    fn force_power_off_is_enable_on_the_left_and_force_pwr_off_on_the_right() {
        assert_eq!((LEFT[ENABLE as usize], RIGHT[FORCE_PWR_OFF as usize]), ("Enable", "Force Pwr Off"));
        // the maintenance mode switch plays no part
        assert_eq!((at("34").load(), at("34M").load()), (Ok(Load::PowerOff), Ok(Load::PowerOff)));
        for other in ["04", "30", "54", "3B", "43"] {
            assert_ne!(at(other).load(), Ok(Load::PowerOff), "{other}");
        }
        // it removes the power from a stopped system and from a reset one, and the panel holds neither after
        let mut p = at("60");
        assert!(matches!(p.load(), Ok(Load::Said(_))) && p.cpu_stop);
        p.switches = "34".parse().unwrap();
        assert_eq!(p.load(), Ok(Load::PowerOff));
        let mut p = at("80");
        assert_eq!(p.load(), Ok(Load::EjectDiskette));
        p.switches = "34".parse().unwrap();
        assert_eq!(p.load(), Ok(Load::PowerOff));
        p.dark();
        assert!(!p.held());
    }

    #[test]
    fn the_right_switch_at_c_asks_an_impl_for_the_address_regeneration() {
        assert_eq!(RIGHT[ADDRESS_REGENERATION as usize], "", "the panel does not name the position");
        assert!(asks_address_regeneration(&at("5C").switches) && asks_address_regeneration(&at("4CM").switches));
        for other in ["50", "52", "5B", "5D", "C5"] {
            assert!(!asks_address_regeneration(&at(other).switches), "{other}");
        }
        assert_eq!(at("5C").switches.reply(), [0x05, 0x0C], "what the VMC reads: the right position in the second byte");
    }

    /// The Lamp Test: 3 on the left, B on the right; every light on the wire, with the power
    /// on or off, and nothing in the trace for it; a rotary switch moved ends it, the
    /// maintenance mode switch does not, and the lights read meanwhile show again.
    #[test]
    fn the_lamp_test_shows_every_light_until_a_rotary_switch_turns() {
        assert_eq!(RIGHT[LAMP_TEST as usize], "Lamp Test");
        assert!(lamp_test(&at("3B").switches) && !lamp_test(&at("2B").switches) && !lamp_test(&at("3A").switches));
        let mut p = at("3B");
        p.dark();
        p.test = Some(PanelTest::Lamp);
        assert_eq!(p.fact(), "MACHINE| s38 switches 3 B maintenance off power off checks power,thermal,sca,machine indicator FFFF manual on run on io on");
        p.power = true;
        let stopped = Lights { control_supply: true, machine_check: true, manual: true, indicator: 0x0821, ..Lights::default() };
        assert_eq!(p.look(10, stopped), Looked::default(), "the test hides the lights: no line, no indicator");
        assert_eq!((p.shown(), p.lights), (ALL_LIT, stopped));
        assert!(p.set_switches(None, None, Some(true)).is_none() && p.test.is_some(), "the maintenance mode switch is no rotary switch");
        assert!(p.set_switches(Some(3), Some(0xB), None).is_none() && p.test.is_some(), "set where they stand: not moved");
        assert_eq!((p.set_switches(None, Some(0), None), p.test), (Some(PanelTest::Lamp), None));
        assert_eq!(p.fact(), "MACHINE| s38 switches 3 0 maintenance on power on checks machine indicator 0821 manual on run off io off");
        let after = p.look(20, stopped);
        assert_eq!((after.line.is_some(), after.indicator), (true, Some(0x0821)), "the lights the test hid are said once it ends");
        assert!(p.set_switches(Some(5), None, None).is_none(), "no test on: nothing ended");
    }

    /// Present Fault/Search: 3 on the left, 8 on the right; with no power fault recorded,
    /// indicators 10-15 lit and 0-9 dark over the machine's other lights, with the power on or
    /// off, and nothing in the trace for it; a rotary switch moved ends it.
    #[test]
    fn present_fault_search_shows_indicators_10_to_15_until_a_rotary_switch_turns() {
        assert_eq!(RIGHT[PRESENT_FAULT_SEARCH as usize], "Present Fault/Search");
        assert!(fault_search(&at("38").switches) && !fault_search(&at("58").switches) && !fault_search(&at("3B").switches));
        assert_eq!(numbered_text(ALL_FAULTS_SHOWN), "0000 0000 0011 1111", "lights 10-15");
        let mut p = at("38");
        p.dark();
        p.test = Some(PanelTest::FaultSearch);
        assert_eq!(p.fact(), "MACHINE| s38 switches 3 8 maintenance off power off checks - indicator 003F manual off run off io off");
        p.power = true;
        let stopped = Lights { control_supply: true, machine_check: true, manual: true, indicator: 0x0821, ..Lights::default() };
        assert_eq!(p.look(10, stopped), Looked::default(), "the search hides the machine's code: no line, no indicator");
        assert_eq!(p.shown(), Lights { indicator: ALL_FAULTS_SHOWN, ..stopped }, "the other lights are the machine's");
        assert_eq!((p.set_switches(Some(0), Some(0), None), p.test), (Some(PanelTest::FaultSearch), None));
        assert_eq!(p.shown(), stopped);
    }

    #[test]
    fn a_light_that_changes_is_a_panel_line_and_a_new_code_an_indicator() {
        let mut p = at("50");
        p.power = true;
        let running = Lights { control_supply: true, run: true, ..Lights::default() };
        let first = p.look(10, running);
        assert_eq!(first.line.as_deref(), Some("PANEL| step 10         lights 0000 [0000 0000 0000 0000]  Control Supply"));
        assert_eq!(first.indicator, None);
        assert_eq!(p.look(20, Lights { io: true, run: false, ..running }), Looked::default(), "Run and I/O alone: no line");
        let stopped = Lights { control_supply: true, machine_check: true, manual: true, indicator: 0x0821, ..Lights::default() };
        let ti = p.look(30, stopped);
        assert_eq!(ti.line.as_deref(), Some("PANEL| step 30         lights 0821 [0000 1000 0010 0001]  Control Supply, Machine Check, Manual"));
        assert_eq!(ti.indicator, Some(0x0821));
        assert_eq!(p.look(40, stopped), Looked::default());
        assert_eq!(p.fact(), "MACHINE| s38 switches 5 0 maintenance off power on checks machine indicator 0821 manual on run off io off");
        p.dark();
        assert_eq!(p.fact(), "MACHINE| s38 switches 5 0 maintenance off power off checks - indicator 0000 manual off run off io off");
        assert!(p.lights.control_supply, "Control Supply stays on with the system's power off");
    }

    /// The Auto-IMPL: the switch on and the function enabled by an IMPL, an interruption makes
    /// the next IMPL the Auto-IMPL, once; the switch off, the check stop, or an interruption
    /// already taken leaves the power off.
    #[test]
    fn an_interruption_is_the_auto_impl_only_with_the_switch_on_and_the_function_enabled() {
        let mut p = at("50");
        assert!(!p.interrupted(), "the switch off");
        p.set_auto_impl(true);
        assert!(!p.interrupted(), "no IMPL has enabled the function yet");
        assert!(!p.ipl_begins());
        p.impl_starts();
        assert!(p.interrupted() && p.auto_impl_pending);
        assert!(!p.interrupted(), "spent until the next IMPL");
        p.auto_impl_pending = true;
        assert!(p.ipl_begins(), "the Auto-IMPL");
        assert!(!p.auto_impl_pending && !p.ipl_begins(), "an IPL refused before its IMPL leaves no mark");
        p.impl_starts();
        assert!(p.auto_impl_enabled);
        p.set_auto_impl(false);
        p.set_auto_impl(true);
        assert!(!p.interrupted(), "turning the switch off disabled the function");
        p.impl_starts();
        p.look(1, Lights { control_supply: true, machine_check: true, manual: true, indicator: 0x0821, ..Lights::default() });
        assert!(!p.interrupted(), "the check stop disabled it");
        p.impl_starts();
        p.dark();
        assert!(p.auto_impl && p.interrupted(), "the power going leaves the switch");
    }

    /// The Auto-IMPL switch is on the wire when it is on, and reads back.
    #[test]
    fn the_auto_impl_switch_is_on_the_wire() {
        let mut p = at("50");
        p.set_auto_impl(true);
        assert_eq!(p.fact(), "MACHINE| s38 switches 5 0 maintenance off auto_impl on power off checks - indicator 0000 manual off run off io off");
        let Some(("s38", crate::viewer::Fact::S38(l))) = crate::viewer::parse_fact(&p.fact()) else { panic!("{}", p.fact()) };
        assert!(l.auto_impl);
        let st = crate::control::status(&[p.fact()], None);
        assert_eq!(st.get("s38_panel").and_then(|s| s.get("auto_impl")).and_then(solstice_formats::json::Value::as_bool), Some(true));
        p.set_auto_impl(false);
        let Some(("s38", crate::viewer::Fact::S38(l))) = crate::viewer::parse_fact(&p.fact()) else { panic!("{}", p.fact()) };
        assert!(!l.auto_impl, "off, the line is as it was before the switch: {}", p.fact());
    }

    #[test]
    fn the_wire_fact_reads_back_into_status_and_run_and_io_are_not_echoed() {
        use solstice_formats::json::Value;
        let mut p = at("20M");
        p.power = true;
        p.look(1, Lights { control_supply: true, run: true, io: true, ..Lights::default() });
        let Some(("s38", crate::viewer::Fact::S38(l))) = crate::viewer::parse_fact(&p.fact()) else { panic!("{}", p.fact()) };
        assert_eq!((l.left, l.right, l.maintenance, l.power, l.run, l.io, l.manual), (2, 0, true, true, true, true, false));
        assert_eq!(crate::viewer::s38_text(&l), "switches 2 Alt IMPL / 0 Normal   maintenance mode   lights 0000   Control Supply, Power On, Run, I/O");
        let st = crate::control::status(&[p.fact()], None);
        let panel = st.get("s38_panel").expect("status names the panel");
        assert_eq!(panel.get("left_name").and_then(Value::as_str), Some("Alt IMPL"));
        assert_eq!(panel.get("maintenance").and_then(Value::as_bool), Some(true));
        assert_eq!(panel.get("lights").and_then(|l| l.get("indicator")).and_then(Value::as_str), Some("0000"));
        let feed = crate::panel_feed::PanelFeed::new();
        feed.echo(true);
        feed.publish(&p.fact(), false);
        p.look(2, Lights { control_supply: true, ..Lights::default() });
        assert!(feed.publish(&p.fact(), false), "the wire carries Run and I/O");
        assert_eq!(feed.take_echo().len(), 1, "the trace is not told of them");
    }

    /// The panel's state reads back as the same bytes: a reset that Eject Diskette left still
    /// holds the processor, and the machine's Auto-IMPL function is as the IMPL left it, so the
    /// operator's switch turned on after the resume IMPLs at a power interruption.
    #[test]
    fn the_reset_and_the_auto_impl_function_survive_a_snapshot() {
        let blob = |p: &S38Panel| {
            let mut w = solstice_formats::state::Writer::new();
            p.save_state(&mut w);
            w.into_bytes()
        };
        let mut a = S38Panel::new(RotarySwitches { left: 5, right: 0, maintenance: false });
        a.reset = true;
        a.set_auto_impl(true);
        a.impl_starts();
        let bytes = blob(&a);
        let mut b = S38Panel::new(RotarySwitches { left: 0, right: 0, maintenance: true });
        let mut r = solstice_formats::state::Reader::new(&bytes, "S38R");
        b.load_state(&mut r).unwrap();
        r.finish().unwrap();
        assert_eq!(blob(&b), bytes, "read back as the same bytes");
        assert_eq!(b.switches, a.switches);
        assert!(b.reset && b.held() && !b.cpu_stop, "the reset holds the processor after the resume");
        assert!(b.auto_impl_enabled && !b.auto_impl, "the function kept, the operator's switch not");
        b.auto_impl = true;
        assert!(b.interrupted(), "the switch on, a power interruption after the resume IMPLs by itself");
    }
}
