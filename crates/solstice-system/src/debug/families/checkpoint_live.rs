//! A live measurement, run by hand (`--ignored`): a real IPL with the instruction clock,
//! a checkpoint saved, `N` steps run, the checkpoint restored and the same `N` steps run again,
//! twice.  Every pass must end at the same step and PC with the same registers, the same
//! events in its window (step, kind, text) and the same machine state (every section but the
//! wall time), and the DASD image must be the one it was before the checkpoint.
//!
//! `CHECKPOINT_LIVE_MACHINE` (a machine directory made by `solstice init`, its clock on
//! instructions), `CHECKPOINT_LIVE_CDROM` (the disc the D IPL reads), `CHECKPOINT_LIVE_OUT`
//! (where the record goes), `CHECKPOINT_LIVE_AT` (the step the checkpoint is saved at),
//! `CHECKPOINT_LIVE_STEPS` (`N`); `CHECKPOINT_LIVE_EXPECT_WRITES` set, the passes must have
//! written the disk.  The run's checkpoints stay, resumable, in the checkpoint directory.

use std::io::Write;
use std::path::{Path, PathBuf};

use solstice_formats::json::{Object, Value};
use solstice_media::medium::{self, Named, Origin};
use solstice_machine_ppcas::machine::Register;

use super::Command as Cp;
use crate::config::{IplSelection, IplType, Keylock};
use crate::debug::families::FamilyCommand;
use crate::debug::tests::{registers, stopped, waiting};
use crate::debug::*;
use crate::media::{Disc, Media};
use crate::run::Step;
use crate::system::{Asked, Ends, Ipl};

fn cp(c: Cp) -> Command {
    Command::Family(FamilyCommand::Checkpoint(c))
}

/// The events file's lines from `from` on, as (step, kind, text).
fn events(path: &Path, from: usize) -> Vec<String> {
    let text = std::fs::read_to_string(path).unwrap_or_default();
    text.lines()
        .skip(from)
        .filter_map(|l| solstice_formats::json::parse(l).ok())
        .map(|v| {
            let f = |k: &str| v.get(k).map(|x| x.dump()).unwrap_or_default();
            // a panel's note of the run's wall time is the host's, not the machine's
            let text = f("text");
            let text = text.split("   [").next().unwrap_or("").to_string();
            format!("{} {} {}", f("step"), f("kind"), text)
        })
        .collect()
}

fn lines(path: &Path) -> usize {
    std::fs::read_to_string(path).map_or(0, |t| t.lines().count())
}

/// A checkpoint package's state sections but the wall time, each (tag, sha256).
fn sections(package: &Path) -> Vec<(String, String)> {
    let bytes = super::package_state(package).unwrap();
    let p = solstice_formats::state::Parsed::parse(&bytes).unwrap();
    p.sections.iter().filter(|s| s.tag != "WALL").map(|s| (s.tag.clone(), s.sha256.clone())).collect()
}

/// The image's facts a write would move: its length, modification time and generation.
fn image_facts(image: &Path) -> (u64, std::time::SystemTime, u64) {
    let m = std::fs::metadata(image).unwrap();
    (m.len(), m.modified().unwrap(), solstice_devices::dasd::generation(image))
}

#[derive(Debug, PartialEq)]
struct Pass {
    step: u64,
    pc: u64,
    registers: Vec<u64>,
    events: Vec<String>,
    sections: Vec<(String, String)>,
    written: i64,
}

#[test]
#[ignore]
fn live_restores_of_one_checkpoint_reproduce_the_steps_events_and_state() {
    let var = |k: &str| std::env::var(format!("CHECKPOINT_LIVE_{k}")).ok();
    let (Some(machine), Some(cdrom), Some(out)) = (var("MACHINE"), var("CDROM"), var("OUT")) else {
        eprintln!("set CHECKPOINT_LIVE_MACHINE, CHECKPOINT_LIVE_CDROM and CHECKPOINT_LIVE_OUT");
        return;
    };
    let at: u64 = var("AT").map_or(20_000_000, |v| v.parse().unwrap());
    let n: u64 = var("STEPS").map_or(80_000_000, |v| v.parse().unwrap());
    let (machine, out) = (PathBuf::from(machine), PathBuf::from(out));
    std::fs::create_dir_all(&out).unwrap();
    let config = crate::assets::load_chassis(machine.to_str().unwrap()).unwrap();
    // the load source's image as the declaration names it, whichever its name and format
    let image = PathBuf::from(&crate::assets::dasd_image_paths(&config, &machine).load_source_unit().expect("the machine declares a disk unit").image);
    let session = crate::session::open_session(&machine, crate::session::TerminalMode::Trace, true, false, Box::new(std::io::sink())).unwrap();
    let ipl = IplSelection { ipl_type: IplType::D, keylock: Keylock::Manual, machine: machine.clone(), ..Default::default() };
    // a compressed disc is decompressed into the machine's cache, as a boot does
    let cache = session.cache_dir(&["media"]);
    let disc = medium::resolve(Some(&Named::given(&cdrom)), Origin::Cdrom, cache.as_deref());
    let media = Media { disc: Disc::of(&disc), cartridge: None };
    let Ok(mut chassis) = crate::vm::VirtualMachine::declared(&machine, config).plug_in(session, "ws5 live", &ipl, media, crate::feed::WindowMode::Off) else {
        panic!("power could not be applied");
    };
    let cow = out.join("cow");
    chassis.start_debug(DebugOptions { api_listen: None, checkpoint_dir: Some(cow.clone()), ..waiting() }).unwrap();
    let handle = chassis.debug.as_ref().unwrap().handle();
    let ev = crate::session::current(&machine).unwrap().join("events.jsonl");
    let record = out.join("live.jsonl");
    let img = image;
    let out_dir = out;
    let driver = std::thread::spawn(move || {
        let mut log = std::fs::File::create(&record).unwrap();
        let mut say = |what: &str, v: Value| {
            let _ = writeln!(log, "{}", Value::from(Object::new().with("what", what).with("reply", v)).dump());
        };
        let all: Vec<Register> = (0..32).map(Register::Gpr).chain([Register::Pc, Register::Lr, Register::Ctr, Register::Msr, Register::Cr, Register::Xer]).collect();
        handle.wait_stop(0, std::time::Duration::from_secs(120)).expect("the first instruction waits");
        let c = handle.attach("ws5-live", true).unwrap();
        let first = stopped(c.send(Command::Step { count: at }));
        say("step to the checkpoint", first.to_json().into());
        let before = image_facts(&img);
        let Ok(Reply::Value(saved)) = c.send(cp(Cp::Save { name: "pre".into() })) else { panic!() };
        say("save pre", saved);
        let mut passes = Vec::new();
        for pass in 0..3 {
            if pass > 0 {
                let Ok(Reply::Value(r)) = c.send(cp(Cp::Restore { name: "pre".into() })) else { panic!() };
                say(&format!("restore pre (pass {pass})"), r);
            }
            let from = lines(&ev);
            let t0 = std::time::Instant::now();
            let rec = stopped(c.send(Command::Step { count: n }));
            let secs = t0.elapsed().as_secs_f64();
            say(&format!("pass {pass}: step {n} ({secs:.1} s)"), rec.to_json().into());
            let regs = registers(&c, &all);
            let events = events(&ev, from);
            let Ok(Reply::Value(list)) = c.send(cp(Cp::List)) else { panic!() };
            let written = list.get("overlays").and_then(Value::as_array).and_then(|o| o.first()).and_then(|o| o.get("written_since")).and_then(Value::as_i64).unwrap_or(-1);
            say(&format!("pass {pass}: list"), list.clone());
            let end = format!("end{pass}");
            let Ok(Reply::Value(_)) = c.send(cp(Cp::Save { name: end.clone() })) else { panic!() };
            let dir = list.get("dir").and_then(Value::as_str).unwrap().to_string();
            let package = PathBuf::from(dir).join("checkpoints").join(format!("{end}.tar"));
            let sections = sections(&package);
            let _ = std::fs::copy(&package, out_dir.join(format!("{end}.tar")));
            say(
                &format!("pass {pass}: summary"),
                Object::new()
                    .with("step", rec.step)
                    .with("pc", hex(rec.pc))
                    .with("events", Value::Array(events.iter().map(|e| Value::from(e.as_str())).collect()))
                    .with("sections", Value::Array(sections.iter().map(|(t, h)| Value::from(format!("{t} {h}"))).collect()))
                    .with("dasd_sectors_written", written)
                    .into(),
            );
            passes.push(Pass { step: rec.step, pc: rec.pc, registers: regs, events, sections, written });
        }
        let after = image_facts(&img);
        say("image", Object::new().with("unchanged", before == after).with("generation", after.2).into());
        c.detach().unwrap();
        (passes, before, after)
    });
    let mut ipl = Ipl::iml(&mut chassis, Asked::Boot, Some(Step(at + n + 1000))).unwrap();
    let _ = ipl.execute(Step(at + n + 1000));
    let stop = ipl.end(Ends::Chassis);
    let (passes, before, after) = driver.join().unwrap();
    let _ = chassis.unplug(stop);
    assert_eq!(before, after, "the DASD image was not written once the checkpoint existed");
    for (i, p) in passes.iter().enumerate().skip(1) {
        assert_eq!((p.step, p.pc), (passes[0].step, passes[0].pc), "restore {i}: where the pass ends");
        assert_eq!(p.sections, passes[0].sections, "restore {i}: the machine's state");
        assert_eq!(p.registers, passes[0].registers, "restore {i}: the registers");
        assert_eq!(p.events, passes[0].events, "restore {i}: the events");
        assert_eq!(p.written, passes[0].written, "restore {i}: the sectors written");
    }
    assert_eq!(passes[0].step, at + n);
    if std::env::var("CHECKPOINT_LIVE_EXPECT_WRITES").is_ok() {
        assert!(passes[0].written > 0, "the passes wrote the disk: {}", passes[0].written);
    }
    // the run's checkpoints stay, resumable: `pre` and one per pass
    let kept = |dir: &Path| std::fs::read_dir(dir).map_or(0, |d| d.flatten().filter(|e| e.path().extension().is_some_and(|x| x == "tar")).count());
    let runs: Vec<PathBuf> = cow.read_dir().unwrap().flatten().map(|e| e.path().join("checkpoints")).filter(|p| p.is_dir()).collect();
    assert_eq!(runs.iter().map(|d| kept(d)).sum::<usize>(), 4, "the run's checkpoints are kept: {runs:?}");
}
