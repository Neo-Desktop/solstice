//! The data-gated V3R2 tests: VLIC from the V3R2 install tape on the IMPI system
//! processor over the bus bridge -- the machine's own SP (solstice-sp), MFIOP (solstice-iop's
//! controllers), the 6335 tape unit over the .tap, and a blank in-memory 6607-030 disk -- run as
//! `solstice_machine::Machine` with the IMPI model, keylock MANUAL, the scripted operator selecting
//! 23 then 24.  The panel's SRC ladder must be [`LADDER`],
//! code for code and step for step, through A600 6001, C617 6206, A601 6004 and C618 6206.
//!
//! `SOLSTICE_V3R2_TAP=media/V3R2-2924/os400_v3r2master.tap cargo test --release -p solstice-machine-impi`
//! (a SIMH .tap of the V3R2 master tape, whose steps the tests pin); without it the tests pass
//! vacuously.

use std::sync::{Arc, Mutex};

use solstice_machine_impi::handover::{Bundle, Contract, Poke, SystemVpd, MS_DEFAULT};
use solstice_machine_impi::{CiscBus, ImpiModel, MfiopDeclaration, BusEvent};
use solstice_machine::error::MachineResult;
use solstice_machine::machine::Callouts;
use solstice_sp::{ServiceProcessor, SpDeclaration};

/// The panel (SP fn 4A) to step 2,620,000: (step, SRC word 1).
const LADDER: [(u64, u32); 68] = [
    (1407342, 0xC601_4106),
    (1411980, 0xC647_4106),
    (1412840, 0xC686_4106),
    (1415763, 0xC699_4106),
    (1425368, 0xC600_6201),
    (1425858, 0xC610_6202),
    (1463273, 0xC610_6204),
    (1482775, 0xD601_6350),
    (1485832, 0xD602_6352),
    (1488718, 0xD603_6353),
    (1522268, 0xC600_6205),
    (1524548, 0xD604_6356),
    (1532236, 0xD605_6355),
    (1535378, 0xD606_6356),
    (1542892, 0xD607_6356),
    (1550543, 0xD608_6356),
    (1560388, 0xD609_6355),
    (1563531, 0xD60A_6356),
    (1573695, 0xD60B_6355),
    (1576836, 0xD60C_6356),
    (1616520, 0xA600_6001),
    (1647910, 0xC617_6206),
    (1648400, 0xC623_6210),
    (1651780, 0xD617_6301),
    (2036712, 0xC610_6209),
    (2052550, 0xC601_4102),
    (2053622, 0xC621_4102),
    (2069148, 0xC699_4102),
    (2086970, 0xD601_6361),
    (2115260, 0xD602_6362),
    (2130687, 0xD60D_6355),
    (2133830, 0xD60E_6356),
    (2141490, 0xD60F_6356),
    (2149648, 0xD610_6355),
    (2152797, 0xD611_6356),
    (2158523, 0xD612_6356),
    (2169677, 0xD613_6356),
    (2183138, 0xD614_6356),
    (2191853, 0xA601_6004),
    (2216086, 0xC618_6206),
    (2238626, 0xD603_6360),
    (2241364, 0xD604_6366),
    (2244492, 0xD605_6361),
    (2251801, 0xD606_6365),
    (2255108, 0xD607_6367),
    (2273557, 0xD608_6362),
    (2285246, 0xD615_6356),
    (2301062, 0xD616_6356),
    (2316593, 0xD617_6356),
    (2332115, 0xD618_6356),
    (2347637, 0xD619_6356),
    (2363159, 0xD61A_6356),
    (2378690, 0xD61B_6356),
    (2394212, 0xD61C_6356),
    (2409734, 0xD61D_6356),
    (2425559, 0xD61E_6356),
    (2441081, 0xD61F_6356),
    (2456603, 0xD620_6356),
    (2472125, 0xD621_6356),
    (2487656, 0xD622_6356),
    (2503178, 0xD623_6356),
    (2518700, 0xD624_6356),
    (2534222, 0xD625_6356),
    (2550047, 0xD626_6356),
    (2565569, 0xD627_6356),
    (2581091, 0xD628_6356),
    (2596613, 0xD629_6356),
    (2612144, 0xD62A_6356),
];

struct Quiet;
impl Callouts<solstice_machine_impi::Processor, ImpiModel> for Quiet {
    fn callout(&mut self, m: &mut solstice_machine_impi::Machine, ea: u64, real: u64, _: &str, _: u64) -> MachineResult<()> {
        m.service(ea, real, self).map(|_| ())
    }
    fn work(&mut self, _: &mut solstice_machine_impi::Machine, _: u32, _: u64, _: u64, _: bool) -> MachineResult<()> {
        Ok(())
    }
}

/// The machine of these tests, as the system declares an F02's: VLIC's loads `bundle` placed by
/// `contract`; the MFIOP with its card type, the tape unit (the cartridge `tap`, or none for a
/// disk IPL) and the load-source disk `disk` (type, model, sectors; over `img`, or held in
/// memory), each behind its controller; keylock MANUAL; the scripted operator pressing `script`; the SP's battery clock
/// at `clock`.
fn machine(bundle: Bundle, contract: Contract, tap: Option<&str>, disk: (&str, &str, u64), img: Option<&std::path::Path>, script: &[u8], clock: Option<solstice_sp::ClockFields>) -> (solstice_machine_impi::Machine, Arc<Mutex<ServiceProcessor>>) {
    use solstice_machine_impi::mfiop::{DiskUnit, Function, LoadSource, Part, TapeUnit, DISK_POSITION, TAPE_POSITION};
    let sp = Arc::new(Mutex::new(ServiceProcessor::new(SpDeclaration { clock })));
    sp.lock().unwrap().declare_panel(Some(0x2), Some(3));
    let pokes = contract.sp.clone();
    let decl = MfiopDeclaration {
        function: Function::Mfiop,
        iop: Part::new(solstice_machine_impi::MFIOP_PART.0, solstice_machine_impi::MFIOP_PART.1),
        tape: Some(TapeUnit { part: Part::new("6335", "001"), serial: "0000000".into(), cartridge: tap.map(Into::into), position: TAPE_POSITION }),
        disks: vec![DiskUnit { part: Part::new(disk.0, disk.1), serial: "0000001".into(), image: img.map(|p| p.to_path_buf()), sectors: disk.2, position: DISK_POSITION, load_source: true }],
        console: None,
        workstation: Part::new(solstice_machine_impi::mfiop::WSC_IOP_PART.0, solstice_machine_impi::mfiop::WSC_IOP_PART.1),
        printers: Vec::new(),
        load_source: if tap.is_some() { LoadSource::Tape } else { LoadSource::Disk },
        card_serial: None,
        console_serial: None,
        lan: None,
    };
    let mut bus = CiscBus::new(sp.clone(), &pokes, &decl, false).unwrap();
    bus.service.script(script);
    let mut cpu = contract.processor(&bundle, bus, solstice_machine_impi::observers(())).unwrap();
    cpu.start().unwrap();
    let mut m = solstice_machine::Machine::assemble(cpu, ImpiModel::default(), std::rc::Rc::new(std::cell::Cell::new(false)));
    m.declare_clock_policy(solstice_machine::ClockPolicy { rate: 4_096_000_000, idle_skip: true, idle_skip_max: 1 << 62, ..Default::default() });
    m.declare_schedule(1 << 16, 0, 1 << 24, None, 0, Vec::new(), false);
    (m, sp)
}

/// The disk unit `init` declares on a CISC model: the 6607-030 (0x7D0000 sectors).
const DISK: (&str, &str, u64) = ("6607", "030", 0x7D_0000);

/// The disk of the factory-disk test, the 6100-001 (0x1EC000 sectors, a type the licensed
/// internal code's own DASD table does not hold) it was recorded on.  The same factory disk
/// as a 6607-030, the default, or a 6602-030 check-stops after C600 4004 (TI R1=FFFF) in this
/// test's disk IPL, where the system's own A02 and F02 installs IPL it: an open finding, of
/// the factory-disk path (the canonical install is the A02's, from a blank disk).
const FACTORY_DISK: (&str, &str, u64) = ("6100", "001", 0x1E_C000);

/// The machine of the ladder tests: VLIC from the cartridge `tap`, a blank 6607-030 in memory,
/// the scripted operator 23 then 24.
fn tape_machine(tap: &str) -> (solstice_machine_impi::Machine, Arc<Mutex<ServiceProcessor>>) {
    let mut f = solstice_media::v3r2::ImlFile::open(std::path::Path::new(&tap)).expect("the install tape");
    let bundle = Bundle { vlic: f.load(0x8070_0800).unwrap(), cat: f.load(0x8070_0810).unwrap(), overlay: Some(f.load(0x8070_0820).unwrap()) };
    machine(bundle, Contract::new(MS_DEFAULT).unwrap(), Some(tap), DISK, None, &[23, 24], None)
}

/// Run `m` to `to` steps: the SRCs shown, (step, words).
fn run_to(m: &mut solstice_machine_impi::Machine, to: u64) -> Vec<(u64, Vec<u32>)> {
    let mut shown = Vec::new();
    while m.processor().cpu.steps < to {
        let pc = m.processor().pc();
        let left = to - m.processor().cpu.steps;
        let out = m.run(pc, left, &mut Quiet).unwrap();
        assert!(out.trap.is_none(), "{:?}", out.trap.map(|r| r.stop_text()));
        for e in m.processor_mut().bus_mut().unwrap().take_events() {
            if let BusEvent::Panel { step, words } = e {
                shown.push((step, words));
            }
        }
    }
    shown
}

#[test]
fn the_panel_shows_the_ladder_through_a600_6001_and_a601_6004() {
    let Ok(tap) = std::env::var("SOLSTICE_V3R2_TAP") else { return };
    let (mut m, sp) = tape_machine(&tap);
    let shown: Vec<(u64, u32)> = run_to(&mut m, 2_620_000).into_iter().map(|(s, w)| (s, w[0])).collect();
    assert_eq!(shown, LADDER.to_vec());
    let p = sp.lock().unwrap().panel().clone();
    assert_eq!(p.words[0], 0xD62A_6356, "the RISC device's panel holds the last display");
    assert!(m.hint_spin_service().asked > 0, "the wait state is the machine's idle service: asked {}", m.hint_spin_service().asked);
}

/// Restore LIC to its end on this tape.  QFILEMCD's 3,914 blocks go to the disk; the tape
/// mark answered 02808000 / 0x83 counts the file, so the SAU reads the trailer, spaces to the next
/// file's labels (QV3R2M0.L2924), finds no model-unique LIC there, unloads the cartridge and asks
/// for the MULIC tape: A602 6051 with the file name QFILEMCD, at 65,255,371.
#[test]
fn restore_lic_ends_asking_for_the_model_unique_lic_tape() {
    let Ok(tap) = std::env::var("SOLSTICE_V3R2_TAP") else { return };
    let (mut m, _sp) = tape_machine(&tap);
    let shown = run_to(&mut m, 65_600_000);
    let (step, words) = shown.last().unwrap();
    assert_eq!((*step, words[0]), (65_255_680, 0xA602_6051));
    assert_eq!(&words[4..6], &[0xD8C6_C9D3, 0xC5D4_C3C4], "'QFILEMCD' in EBCDIC");
    assert!(shown.iter().all(|(_, w)| w[0] >> 28 != 0xB), "no B6xx error SRC on the way");
    let bus = m.processor_mut().bus_mut().unwrap();
    assert_eq!(bus.service.tape_state().unwrap(), "6382 tape unit, no cartridge", "the tape model's own name for its state");
    assert_eq!(bus.service.translated().get(&solstice_machine_impi::mfiop::Translation::TapeMark), Some(&1), "the one data-ending read");
    let writes: u64 = bus.service.served().iter().filter(|((_, c), _)| *c == 0x2003).map(|(_, n)| n).sum();
    assert!(writes > 3_900, "QFILEMCD's blocks written with verify: {writes}");
}

/// From the factory load-source disk (solstice_media::cisc_factory, the tape's segment
/// directory), Restore LIC needs only function 23 and ends at C601 6299 at 69,647,214
/// and asks the SP for the IPL (0x84C, then 0x14E).  Then the disk IPL
/// from what it wrote (80700810 at 0, 80700800 + 80700801 expanded at 0x60000, 80700820's first
/// 64 KB at 0x10000; the staged IPL parameters at SP 0x0A80; the PD at 0x120000): the ACQ's
/// monitored CRE wakes the CRE generation task, storage management creates its tasks, C600 4007
/// follows, and the IPL runs on to DST's console verdict, A600 5001.
#[test]
fn the_factory_disk_restores_to_c601_6299_and_ipls_from_disk_to_dsts_console_verdict() {
    let Ok(tap) = std::env::var("SOLSTICE_V3R2_TAP") else { return };
    use solstice_media::cisc_factory::{FactoryDisk, TapeLic, SECTOR};
    let dir = std::env::temp_dir().join(format!("solstice-factory-disk-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let img = dir.join("dasd0.img");
    std::fs::File::create(&img).unwrap().set_len(FACTORY_DISK.2 * SECTOR as u64).unwrap();
    let lic = TapeLic::from_tape(std::path::Path::new(&tap)).unwrap();
    FactoryDisk::f02("F02", "2584", 0x8180_00E1, Some(&lic)).write(&img).unwrap();
    let mut f = solstice_media::v3r2::ImlFile::open(std::path::Path::new(&tap)).unwrap();
    let bundle = Bundle { vlic: f.load(0x8070_0800).unwrap(), cat: f.load(0x8070_0810).unwrap(), overlay: Some(f.load(0x8070_0820).unwrap()) };
    let vpd = SystemVpd::new("F02", "2584");
    let (mut m, _sp) = machine(bundle, Contract::new(MS_DEFAULT).unwrap().with_system_vpd(&vpd), Some(&tap), FACTORY_DISK, Some(&img), &[23], None);
    let mut shown = Vec::new();
    let mut takes = None;
    while takes.is_none() && m.processor().cpu.steps < 70_000_000 {
        let pc = m.processor().pc();
        let out = m.run(pc, 1 << 20, &mut Quiet).unwrap();
        assert!(out.trap.is_none(), "{:?}", out.trap.map(|r| r.stop_text()));
        for e in m.processor_mut().bus_mut().unwrap().take_events() {
            match e {
                BusEvent::Panel { step, words } => shown.push((step, words[0])),
                BusEvent::Takes { step, what: solstice_machine_impi::Takes::Ipl, function } => takes = Some((step, function)),
                _ => {}
            }
        }
    }
    // Restore LIC's 3,967 displays (C601 6299 twice: posted, then with the SP I/O's staging)
    assert_eq!(shown.len(), 3_967, "the SRCs to Restore LIC's end");
    assert!(!shown.iter().any(|(_, w)| *w == 0xA601_6004 || *w == 0xA602_6051), "no install prompt, no MULIC");
    assert_eq!(&shown[3_965..], &[(69_646_058, 0xC601_6299), (69_647_137, 0xC601_6299)]);
    assert_eq!(takes, Some((69_647_411, 0x14E)), "the directed programmed IPL");
    let staged = m.processor_mut().bus_mut().unwrap().service.read_storage(0x0E00, 0x40).unwrap().to_vec();
    assert_eq!(&staged[..0x22], &[0x41, 0, 0, 0x10, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0x26, 0x42][..]);
    let _ = m.processor_mut().bus_mut().unwrap().service.detach();
    drop(m);
    // the disk IPL from what Restore LIC wrote
    let mut d = solstice_media::v3r2::DiskIplDirectory::open(&img).unwrap();
    assert_eq!((d.imd1_sector, d.entries.len()), (0, 965));
    let mut vlic = d.load_expanded(0x8070_0800).unwrap();
    vlic.extend(d.load_expanded(0x8070_0801).unwrap());
    assert_eq!(vlic.len(), 0x400 + 0x9_BA00);
    let mut overlay = d.load_expanded(0x8070_0820).unwrap();
    overlay.truncate(0x10000);
    let bundle = Bundle { vlic, cat: d.load_expanded(0x8070_0810).unwrap(), overlay: Some(overlay) };
    let mut contract = Contract::new(MS_DEFAULT).unwrap().with_system_vpd(&vpd).disk_ipl();
    contract.sp.push(Poke { at: 0x0A80, bytes: staged, why: "the staged IPL parameters" });
    let disk_ipl = |img: &std::path::Path, to: u64| {
        // the SP's battery clock (a date chosen here): VLIC's resource manager reads it
        // (SP function 0x40) after C600 4007
        let clock = Some(solstice_sp::ClockFields { year: 1997, month: 10, day: 12, hour: 12, minute: 0, second: 0 });
        let (mut m, _sp) = machine(bundle.clone(), contract.clone(), None, FACTORY_DISK, Some(img), &[], clock);
        let mut shown = Vec::new();
        let stop = loop {
            let pc = m.processor().pc();
            let left = to - m.processor().cpu.steps;
            let out = m.run(pc, left.min(1 << 20), &mut Quiet).unwrap();
            for e in m.processor_mut().bus_mut().unwrap().take_events() {
                if let BusEvent::Panel { step, words } = e {
                    shown.push((step, words[0]));
                }
            }
            if let Some(r) = out.trap {
                break Some(r);
            }
            if m.processor().cpu.steps >= to {
                break None;
            }
        };
        let cpu = m.processor_mut();
        let digest = solstice_formats::sha256::hex_digest(cpu.cpu.mem.ram());
        let bus = cpu.bus_mut().unwrap();
        let count = |codes: &[u16]| -> u64 { bus.service.served().iter().filter(|((r, c), _)| *r == Some(solstice_machine_impi::mfiop::Route::Disk) && codes.contains(c)).map(|(_, n)| n).sum() };
        let io = (count(&[0x1001, 0x1081]), count(&[0x2001, 0x2003, 0x2083]));
        let _ = bus.service.detach();
        (shown, stop.map(|r| (r.steps, r.halt)), io, digest)
    };
    let ladder = [(2_036_343, 0xC600_4003),
        (2_054_095, 0xC601_4106),
        (2_058_825, 0xC647_4106),
        (2_059_685, 0xC686_4106),
        (2_062_606, 0xC699_4106),
        (2_065_179, 0xC600_4004),
        (2_511_194, 0xC600_4005),
        (2_512_305, 0xC600_4006)];
    let (shown, stop, _, _) = disk_ipl(&img, 400_000_000);
    let mut past = ladder[..6].to_vec();
    // VLIC initialization runs into the console manager; the F02's MFIOP reports its card type
    // (2642), the IOP answers asynchronous requests in 100,000 steps, HWA counts pins, Read VPD
    // carries its length -- so the console manager processes the IOP's resources (4305, once for
    // each of the IOP's six resource entries: the IOP, each storage device and its controller),
    // finishes (4307), takes
    // the RAS focal point (4014), and DST, finding no workstation IOP for a console, shows
    // A600 5001 and waits.  The steps depend on '51 e7' setting the CC (a VLIC routine
    // expands whole modules by it), on the 6100-001's 0x1EC000 sectors, and on EPDE's reference
    // and valid tests (a page-in setting no reference bit), a pin count pinning, the change bit
    // being the PD entry's byte 0 bit 0x20, and RPDE freeing the entry.
    past.extend([
        (2_641_181, 0xC600_4005),
        (2_642_292, 0xC600_4006),
        (232_036_175, 0xC600_4007),
        (233_473_276, 0xC600_4010),
        (234_007_576, 0xC600_1800),
        (234_153_119, 0xC601_4101),
        (234_154_192, 0xC621_4101),
        (234_172_553, 0xC600_4008),
        (234_215_622, 0xC600_4011),
        (234_231_199, 0xC600_4012),
        (234_232_671, 0xC600_4013),
        (234_337_035, 0xC600_4300),
        (234_352_324, 0xC600_4310),
        (234_537_798, 0xC601_4304),
        (234_983_642, 0xC601_4305),
        (235_088_768, 0xC601_4305),
        (235_093_740, 0xC601_4305),
        (235_098_999, 0xC601_4305),
        (235_115_320, 0xC601_4305),
        (235_128_868, 0xC600_4307),
        (236_767_253, 0xC600_4014),
        (236_789_557, 0xA600_5001),
    ]);
    assert_eq!(shown, past);
    assert_eq!(stop, None, "DST waits at A600 5001");
    std::fs::remove_dir_all(&dir).unwrap();
}
