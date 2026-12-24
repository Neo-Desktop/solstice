//! The System/38's snapshots: the machine's state between two laps, as the CISC machine keeps
//! its own (`solstice snapshot DIR`, `boot --snapshot-at`), and the resume (`init DIR2 --from
//! PACKAGE`, then `boot DIR2 --resume`).
//!
//! **The state.**  The sections, each at [`S38_STATE_VERSION`]:
//!
//! | section | what |
//! |---|---|
//! | `IMPI` | the processor: registers, main store and its tags, the clock and timers, the posted work |
//! | `S38P` | the processor's System/38 own: the OU tasks waiting on a pending FOB, the I/O resolved address registers, the ORE completions a page fault held, the translator's tables |
//! | `S38C` | the channel: every unit's registers and what it owes (an attention, a sense, a read's input), the diskettes in the magazines, the reel's position, the work stations' queues, what is out on each communications line |
//! | `S38D` | the console device: its buffer, cursor, keyboard and outstanding read, its alarm and Attention light |
//! | `S38M` | what the drives hold: the reel the operator mounted |
//! | `S38R` | the run: the IPL's number, the panel (its switches, CPU Stop, the reset Eject Diskette left, the machine's Auto-IMPL function), each work station's display |
//! | `CENS` | the wait census |
//!
//! **The drives.**  The 62PCs' and the 9332's images are written through, so between laps each
//! file is the disk the state saw: the snapshot copies each one there is beside the package, in
//! `<package>.dasd/` under its own name, and `init --from` copies them again into the new
//! machine's storage.  The diskettes and the reel are named by path, as the CISC machine names
//! its media: the resume opens each file again and refuses one that no longer holds what the
//! state does.
//!
//! **The printers.**  A printer station's session is the channel's state (bound, paced, the
//! responses it owes); its renderer is the host's, and is not.  A resume starts each printer's
//! renderer new: what CPF writes of a job that was printing when the snapshot was taken goes to
//! a new job file in the station's folder.

use super::*;
use crate::snapshot::{self as snap, Member};
use solstice_formats::json::{Object, Value};
use solstice_formats::state::{File, Parsed, Reader, StateError, Writer};

/// The version of each section the System/38's state carries.  2: a work station's state in
/// `S38C` says whether its LU-LU session is paced (a printer's).  3: the 3410's state in `S38C`
/// carries the unit check its next sense reports.  4: `S38C` names which of the six 62PC drives
/// there are (bit n - 1 for drive n), not how many of two.  5: `S38C` carries the communications
/// IOC's lines.  6: the processor's clock in `IMPI` carries what the SETTODs have moved the time
/// of day by.  7: the processor's state in `IMPI` no longer carries a TDE halfword per SVL CRE.
/// 8: the processor's HLIC layout carries the frame-word unit, 0 on the System/38.  9: `S38C`
/// carries each communications line's autopoll.  10: `S38C` carries the 3370 attachment's buffer
/// and actuators.  11: `S38C` names the 9332's or the 9335's disk and each 3370 actuator's model;
/// `S38D` carries the console's alarm, its Attention light and whether its read gave way; `S38R`
/// carries the panel's reset and the machine's Auto-IMPL function (#249).  12: `S38C` no longer
/// carries the units' command logs, which grew with every disk operation (#391).
pub(crate) const S38_STATE_VERSION: u16 = 12;

/// The sections a System/38 snapshot carries, in order; a resume reads every one.
pub(crate) const S38_SECTIONS: [&str; 7] = ["IMPI", "S38P", "S38C", "S38D", "S38M", "S38R", "CENS"];

/// The files in the machine's storage that hold the drives' disks: the 62PCs at OU X'11',
/// X'51', X'91', X'D1', X'10' and X'50', the 9332's or the 9335's actuators at X'C0'-X'EF', the
/// 3370s' at X'C0'-X'CF' (model 1 or 2).  A snapshot carries each one there is.
pub(crate) fn drive_files() -> Vec<String> {
    use solstice_machine_impi::s38_9332::{Dfc, Disk as Dasd};
    let pcs = (1..=solstice_machine_impi::s38::Disk::DRIVES).map(solstice_machine_impi::s38::Disk::file);
    let actuators = Dasd::ALL.into_iter().flat_map(|d| Dfc::ACTUATORS.map(|ou| d.file(ou)));
    use solstice_machine_impi::s38_3370::{Actuator, Model, Nfp};
    let s3370 = [Model::One, Model::Two].into_iter().flat_map(|m| Nfp::OUS.map(|ou| Actuator::file(m, ou)));
    pcs.chain(actuators).chain(s3370).collect()
}

/// Section `tag` of the state `p`, read at the System/38's version.
fn section<'a>(p: &'a Parsed, tag: &str) -> Result<Reader<'a>, String> {
    p.require(tag).and_then(|s| s.reader(&[S38_STATE_VERSION])).map_err(|e| format!("{tag}: {e}"))
}

/// Whether `p` is a System/38's state: every section [`S38_SECTIONS`] names and no other.
pub(super) fn check_sections(p: &Parsed) -> Result<(), String> {
    for tag in S38_SECTIONS {
        p.require(tag).map_err(|e| format!("not a System/38's state: {e}"))?;
    }
    if let Some(x) = p.sections.iter().find(|s| !S38_SECTIONS.contains(&s.tag.as_str())) {
        return Err(format!("the state carries a section {} the System/38 does not (an AS/400's state?)", x.tag));
    }
    Ok(())
}

/// The media the state's drives held, into the chassis: read before the channel is built, which
/// mounts the reel the chassis names.
pub(super) fn restore_media(chassis: &mut Chassis, p: &Parsed) -> Result<(), String> {
    let mut r = section(p, "S38M")?;
    chassis.drive.load_state(&mut r).map_err(|e| format!("S38M: {e}"))?;
    r.finish().map_err(|e| format!("S38M: {e}"))
}

/// The state's processor and channel read over `cpu`, which the resume built over a channel
/// declared as the IPL declares it.
pub(super) fn restore(cpu: &mut S38Processor, p: &Parsed) -> Result<(), String> {
    solstice_machine_impi::snapshot::load(cpu, &mut section(p, "IMPI")?).map_err(|e| format!("IMPI: {e}"))?;
    let mut r = section(p, "S38P")?;
    let s38: solstice_cpu_impi::system::state::S38State = r.get().map_err(|e| format!("S38P: {e}"))?;
    r.finish().map_err(|e| format!("S38P: {e}"))?;
    cpu.restore_s38(s38).map_err(|e| format!("S38P: {e}"))?;
    solstice_machine_impi::census(cpu.observer()).load(&mut section(p, "CENS")?).map_err(|e| format!("CENS: {e}"))?;
    let mut r = section(p, "S38C")?;
    cpu.bus_mut().ok_or("the channel is not there")?.load_state(&mut r).map_err(|e| format!("S38C: {e}"))?;
    r.finish().map_err(|e| format!("S38C: {e}"))
}

impl Run<'_> {
    /// The machine's state as the snapshot's sections; each diskette's grown records written to
    /// its file first, so the file is the diskette the state holds.
    fn state_file(&self, m: &mut S38Machine) -> Result<File, StateError> {
        if let Some(b) = m.processor_mut().bus_mut() {
            solstice_machine_impi::s38_state::flush_diskettes(&mut b.magazine).map_err(|e| StateError::new(format!("a diskette's file: {e}")))?;
        }
        let cpu = m.processor();
        let mut f = File::new();
        f.section("IMPI", S38_STATE_VERSION, |w| solstice_machine_impi::snapshot::save(cpu, w))?;
        f.section("S38P", S38_STATE_VERSION, |w| w.put(&cpu.s38_state()))?;
        let mut w = Writer::new();
        cpu.bus().ok_or_else(|| StateError::new("the channel is not there"))?.save_state(&mut w)?;
        f.add("S38C", S38_STATE_VERSION, w.into_bytes())?;
        f.section("S38D", S38_STATE_VERSION, |w| self.device.lock().unwrap_or_else(|e| e.into_inner()).save_state(w))?;
        f.section("S38M", S38_STATE_VERSION, |w| self.chassis.drive.save_state(w))?;
        let mut w = Writer::new();
        self.save_run(&mut w)?;
        f.add("S38R", S38_STATE_VERSION, w.into_bytes())?;
        f.section("CENS", S38_STATE_VERSION, |w| solstice_machine_impi::census(cpu.observer()).save(w))?;
        Ok(f)
    }

    /// The run's own state (`S38R`): the IPL's number, the panel, the console's session, each
    /// work station's display and session.
    fn save_run(&self, w: &mut Writer) -> Result<(), StateError> {
        w.u32(self.chassis.ipl_number);
        let panel = self.chassis.s38.as_ref();
        w.bool(panel.is_some());
        if let Some(p) = panel {
            p.save_state(w);
        }
        w.bool(self.bound);
        w.count(self.work.len());
        for l in &self.work {
            w.put(&l.key);
            w.bytes(&l.image);
            w.bool(l.bound);
            w.bool(l.on);
            l.display.save_state(w)?;
        }
        Ok(())
    }

    /// The state [`Run::save_run`] wrote, and the console device's, over the run the resume
    /// built.
    pub(super) fn load_run(&mut self, p: &Parsed) -> Result<(), String> {
        let mut r = section(p, "S38D")?;
        let mut dev = self.device.lock().unwrap_or_else(|e| e.into_inner());
        dev.load_state(&mut r).map_err(|e| format!("S38D: {e}"))?;
        r.finish().map_err(|e| format!("S38D: {e}"))?;
        // the console's client is shown the buffer at the first look
        dev.changed = true;
        drop(dev);
        let mut r = section(p, "S38R")?;
        let e = |e: StateError| format!("S38R: {e}");
        self.chassis.ipl_number = r.u32().map_err(e)?;
        if r.bool().map_err(e)? {
            match self.chassis.s38.as_mut() {
                Some(panel) => panel.load_state(&mut r).map_err(e)?,
                // a state with a panel over a run without one: read past it
                None => crate::s38_panel::S38Panel::new(crate::config::RotarySwitches { left: 0, right: 0, maintenance: false }).load_state(&mut r).map_err(e)?,
            }
        }
        // the console's session is bound again at its first picture
        let _bound = r.bool().map_err(e)?;
        let n = r.count().map_err(e)?;
        if n != self.work.len() {
            return Err(format!("S38R: {n} work station(s) in the state, {} declared here", self.work.len()));
        }
        for l in &mut self.work {
            let key: StationKey = r.get().map_err(e)?;
            if key != l.key {
                return Err(format!("S38R: the state's work station {:02X}-{:02X} is not this machine's {}", key.0, key.1, l.name));
            }
            l.image = r.bytes().map_err(e)?.to_vec();
            l.bound = r.bool().map_err(e)?;
            l.on = r.bool().map_err(e)?;
            l.display.load_state(&mut r).map_err(e)?;
        }
        r.finish().map_err(e)
    }

    /// After a resume: each work station's link told what the run last told it -- a bound
    /// session with the station's screen as CPF wrote it.  Its client attaching is the station
    /// switched on again, as at any time in the run.
    pub(super) fn stations_as_restored(&mut self) {
        for l in &mut self.work {
            let Some(link) = self.chassis.consoles.get(&l.lu).and_then(|c| c.link.as_ref()) else { continue };
            if l.bound {
                link.set_screen_image(&l.image);
                link.station_bound();
            }
            // no client is attached in the new process yet
            l.on = false;
        }
    }

    /// Take the snapshot `req` asks for, between laps: the package written, the drives' images
    /// copied beside it, the request answered; the run goes on unless it asked to stop.
    pub(super) fn take_snapshot(&mut self, m: &mut S38Machine, req: snap::Request) {
        // what the channel and the console said first: the state holds no event not yet taken
        self.drain(m);
        let steps = m.processor().cpu.steps;
        let began = std::time::Instant::now();
        let reason = if req.reason.is_empty() { String::new() } else { format!(" ({})", req.reason) };
        let fail = |run: &mut Run, req: &snap::Request, why: String| {
            let text = format!("SNAPSHOT at step {steps} not written: {why}");
            run.chassis.session.event(Step(steps), "RUN", &text, None, "machine");
            snap::told(req, None, Some(&text));
        };
        let file = match self.state_file(m) {
            Ok(f) => f,
            Err(e) => return fail(self, &req, format!("the state cannot be saved: {e}")),
        };
        let storage = crate::assets::storage(&self.chassis.session.machine);
        let folder = storage.join(snap::SNAPSHOTS);
        let base = snap::package_base(&folder, snap::Kind::Snapshot, Step(steps));
        let copies = std::path::PathBuf::from(format!("{}.dasd", base.display()));
        let disks = match copy_drives(&storage, &copies) {
            Ok(d) => d,
            Err(e) => {
                let _ = solstice_host::fs::remove_tree(&copies);
                return fail(self, &req, e);
            }
        };
        let task = m.processor_mut().tname();
        let cpu = m.processor();
        let mut o = snap::manifest_head(self.chassis, snap::PACKAGE_FORMAT, "snapshot", &req.reason, Step(steps), cpu.pc());
        o.set("machine_kind", snap::MachineKind::S38.name());
        o.set("task", task);
        o.set("ipl_number", self.chassis.ipl_number as i64);
        o.set("disks_carried", !disks.is_empty());
        // the rotary switches as `--ipl` names them: what a resume's IPL selection is
        let switches = self.chassis.s38.as_ref().map_or_else(String::new, |p| p.switches.digits());
        o.set(
            "boot",
            Object::new()
                .with("ipl_type", "")
                .with("keylock", "")
                .with("device", "")
                .with("cdrom", "")
                .with("tape", self.chassis.drive.media.cartridge.as_ref().map_or(String::new(), |c| c.named.to_string()))
                .with("rotary_switches", switches),
        );
        o.set("disks", Value::Array(disks.iter().map(snap::DiskRef::to_json).collect()));
        snap::manifest_tail(&mut o, self.chassis, &file);
        let mut members: Vec<(String, Member)> = vec![
            ("manifest.json".to_string(), Member::Bytes(Value::from(o).dump_pretty(1).into_bytes())),
            ("machine.state".to_string(), Member::State(&file)),
        ];
        members.extend(snap::config_members(&self.chassis.session.machine, Some(&self.chassis.session.dir), false));
        let names: Vec<String> = members.iter().map(|(n, _)| n.clone()).collect();
        let mut readme = snap::readme(snap::Kind::Snapshot, &req.reason, Some(Step(steps)), &names);
        if !disks.is_empty() {
            readme.push_str(&format!(
                "\nThe System/38's drive images (its 62PCs, its 9332) are copied BESIDE this file, in {}.dasd/ (not inside\nit): they hold everything on the system's disks.  `solstice init DIR --from` this file copies them\nagain, so the snapshot resumes as often as it is made a machine.  The diskettes and the tape reel\nare named by path: a resume opens them again where they were.\n",
                base.file_name().map_or_else(String::new, |n| n.to_string_lossy().to_string())
            ));
        }
        members.insert(0, ("README.txt".to_string(), Member::Bytes(readme.into_bytes())));
        match snap::write_package(&base, &members, false) {
            Ok((path, size)) => {
                let tidied = snap::tidy_snapshots(&mut |_| {}, &folder, self.chassis.config.snapshots.keep, &path);
                let stops = if req.stop { "; the machine stops" } else { "; the run goes on" };
                let where_ = if disks.is_empty() { "no drive image".to_string() } else { format!("the drive images copied to {}", copies.display()) };
                let text = format!(
                    "SNAPSHOT at step {steps}{reason}: {} ({size} bytes; machine.state {} bytes), {where_} ({:.1} s){stops}",
                    path.display(),
                    file.len(),
                    began.elapsed().as_secs_f64()
                );
                self.chassis.session.event(Step(steps), "RUN", &text, None, "machine");
                for line in tidied {
                    self.chassis.session.event(Step(steps), "RUN", &format!("SNAPSHOT: {line}"), None, "machine");
                }
                snap::told(&req, Some(&path), None);
            }
            Err(e) => {
                let _ = solstice_host::fs::remove_tree(&copies);
                return fail(self, &req, format!("the package: {e}"));
            }
        }
        if req.stop {
            self.end = Some((Class::Operator, format!("OPERATOR: snapshot at step {steps}{reason} -- stopped cleanly")));
            m.request_stop();
        }
    }
}

/// Each drive file in the machine's storage `storage` ([`drive_files`]) copied (sparse) into
/// `copies`, under its own name: the snapshot's disks, named in its manifest by that name as
/// their unit, each with the image the state saw as its `state_image`.
fn copy_drives(storage: &std::path::Path, copies: &std::path::Path) -> Result<Vec<snap::DiskRef>, String> {
    let mut out = Vec::new();
    for name in drive_files() {
        let src = storage.join(&name);
        if !src.is_file() {
            continue;
        }
        std::fs::create_dir_all(copies).map_err(|e| format!("{}: {e}", copies.display()))?;
        let dst = copies.join(&name);
        crate::cisc::copy_sparse(&src, &dst)?;
        let mut r = snap::DiskRef::of(&name, &dst.display().to_string())?;
        r.state_image = Some(src.display().to_string());
        out.push(r);
    }
    Ok(out)
}

/// `init DIR --from PACKAGE` for a System/38's snapshot: each drive image the package carries
/// copied into the new machine's storage under its own name, the declaration and the state put
/// where `boot --resume` reads them.  What was made.
pub(crate) fn init_from(dir: &std::path::Path, package: &str, value: Value, manifest: snap::Manifest, state: &[u8], chassis: &[u8]) -> Result<Vec<String>, String> {
    let chassis_path = dir.join(crate::assets::CHASSIS_FILE);
    crate::config::load_bytes(chassis, &chassis_path.display().to_string()).map_err(|e| e.0)?;
    for r in &manifest.disks {
        if !drive_files().contains(&r.unit) {
            return Err(format!("{package}: the manifest names a drive {:?} the System/38 does not have", r.unit));
        }
        if let Some(why) = r.changed() {
            return Err(format!("{package}: the image it carries: {why}"));
        }
    }
    let storage = crate::assets::storage(dir);
    std::fs::create_dir_all(&storage).map_err(|e| format!("{}: {e}", storage.display()))?;
    snap::begin_resume(&storage)?;
    let mut made = vec![format!("{}: a machine resumed from {} ({} at step {})", dir.display(), package, manifest.kind, manifest.step)];
    let mut disks = manifest.disks.clone();
    for r in &mut disks {
        let dst = storage.join(&r.unit);
        if std::fs::symlink_metadata(&dst).is_ok() {
            std::fs::remove_file(&dst).map_err(|e| format!("{}: {e}", dst.display()))?;
        }
        crate::cisc::copy_sparse(std::path::Path::new(&r.image), &dst)?;
        let (from, named) = (r.image.clone(), r.named_in_state().to_string());
        *r = snap::DiskRef::of(&r.unit, &dst.display().to_string())?;
        r.made_from = Some(named);
        made.push(format!("drive {} -> {} (copied from {from})", r.unit, r.image));
    }
    let mut v = value;
    if let Value::Object(o) = &mut v {
        o.set("disks", Value::Array(disks.iter().map(snap::DiskRef::to_json).collect()));
    }
    snap::whole(&chassis_path, chassis)?;
    snap::commit_resume(&storage, state, &v.dump_pretty(1).into_bytes())?;
    Ok(made)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The drives a machine's storage holds are copied beside the package under their own
    /// names, each naming the image the state saw; a machine with none carries none.
    #[test]
    fn the_drive_files_there_are_are_copied_under_their_own_names() {
        let dir = std::env::temp_dir().join(format!("s38-snap-drives-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let storage = dir.join("storage");
        std::fs::create_dir_all(&storage).unwrap();
        let copies = dir.join("snap.dasd");
        assert!(copy_drives(&storage, &copies).unwrap().is_empty());
        assert!(!copies.exists(), "no drive, no folder");
        std::fs::write(storage.join("62PC1.img"), [7u8; 1024]).unwrap();
        std::fs::write(storage.join("62PC4.img"), [4u8; 1024]).unwrap();
        std::fs::write(storage.join("9332-C1.img"), [9u8; 512]).unwrap();
        std::fs::write(storage.join("9335-C0.img"), [5u8; 512]).unwrap();
        std::fs::write(storage.join("9335-CF.img"), [6u8; 512]).unwrap();
        let disks = copy_drives(&storage, &copies).unwrap();
        assert_eq!(disks.iter().map(|d| d.unit.as_str()).collect::<Vec<_>>(), ["62PC1.img", "62PC4.img", "9332-C1.img", "9335-C0.img", "9335-CF.img"]);
        assert_eq!(std::fs::read(copies.join("62PC1.img")).unwrap(), [7u8; 1024]);
        assert_eq!(disks[0].named_in_state(), storage.join("62PC1.img").display().to_string());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A state with another machine's section, or without one of the System/38's, is refused.
    #[test]
    fn only_a_system_38s_sections_are_taken() {
        let mut f = File::new();
        for tag in S38_SECTIONS {
            f.add(tag, S38_STATE_VERSION, Vec::new()).unwrap();
        }
        let bytes = f.to_bytes();
        assert_eq!(check_sections(&Parsed::parse(&bytes).unwrap()), Ok(()));
        f.add("CBUS", 7, Vec::new()).unwrap();
        let bytes = f.to_bytes();
        assert!(check_sections(&Parsed::parse(&bytes).unwrap()).unwrap_err().contains("section CBUS"));
        let mut f = File::new();
        f.add("IMPI", 7, Vec::new()).unwrap();
        let bytes = f.to_bytes();
        assert!(check_sections(&Parsed::parse(&bytes).unwrap()).unwrap_err().starts_with("not a System/38's state"));
    }
}
