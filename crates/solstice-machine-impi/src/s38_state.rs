//! The System/38 channel's state between two instructions, for a snapshot and its resume: each
//! unit's registers and what it owes the processor (an attention, a pending read's input, the
//! sense of an exception), in the encoding of `solstice_formats::state`
//! ([`S38Channel::save_state`], [`S38Channel::load_state`]).
//!
//! What a unit holds of the host is not state, and the resume builds it again as the IPL does:
//! the 62PC's, the 9332's and the 3370's images (the snapshot carries copies of the files, and
//! the drives are opened on them), the diskettes' and the reel's files (named by path, each
//! opened again and refused by name when it is no longer what the state saw), and the console
//! device and the work stations, which the channel shares with the system.  The console device's
//! own state is saved by the system beside the channel's
//! ([`crate::s38_console::ConsoleDevice::save_state`]).

use solstice_devices::traits::StorageUnit;
use solstice_formats::state::{Reader, State, StateError, Writer};
use solstice_formats::state_struct;

use crate::s38::{Diskette, Ioce, Magazine, S38Channel, Sca, Selected};
use crate::s38_3370::Nfp;
use crate::s38_9332::{Dfc, Iop};
use crate::s38_wsc::{Inbound, Station, Stations};

state_struct!(Ioce { status, started, writes });
state_struct!(Sca { ram2, ram2_log, c21, c34, switches, attention, power_off, ioce });
state_struct!(Iop { loads, wrap } skip { commands = Default::default() });
state_struct!(Inbound { session, kind, data });
state_struct!(Station { output, input, powered, active, bound, writes, reads, paced } skip { bound_as = None });
state_struct!(Stations { by_key, event });

impl State for Selected {
    fn put(&self, w: &mut Writer) {
        match self {
            Selected::Impl => w.u8(0),
            Selected::Position(p) => {
                w.u8(1);
                w.u8(*p);
            }
            Selected::None => w.u8(2),
        }
    }
    fn get(r: &mut Reader) -> Result<Self, StateError> {
        Ok(match r.u8()? {
            0 => Selected::Impl,
            1 => Selected::Position(r.u8()?),
            2 => Selected::None,
            _ => return Err(r.error("not a 72MD selection")),
        })
    }
}

impl S38Channel {
    /// The channel's state: every unit's, but the console device's and the images' (above).
    pub fn save_state(&self, w: &mut Writer) -> Result<(), StateError> {
        // OU 00 (the units' command logs are not state: CommandLog)
        w.put(&self.unit0.polls);
        w.put(&self.unit0.attentions);
        w.put(&self.sca);
        save_magazine(&self.magazine, w)?;
        // the 62PCs: which drives there are
        w.u8(drives(&self.disk));
        // the 9332
        w.bool(self.dfc.is_some());
        if let Some(d) = &self.dfc {
            // which disk the actuators are: a 9335's state does not fit a 9332's machine
            w.str(d.disk.name());
            w.put(&d.iop);
            w.count(d.actuators.len());
            for a in &d.actuators {
                w.u8(a.ou);
            }
            // the IOP at X'97', when strings 3 and 4 have actuators (a state without them has none)
            if d.has_second_iop() {
                w.put(&d.iop2);
            }
        }
        // the 3370s: the attachment's buffer and each actuator's model and sense
        w.bool(self.nfp.is_some());
        if let Some(n) = &self.nfp {
            w.put(&n.buffer);
            w.count(n.actuators.len());
            for a in &n.actuators {
                w.u8(a.ou);
                // which model: a model 2's sense and cylinders do not fit a model 1's machine
                w.u8(a.model.number());
                w.put(&a.sensed);
            }
        }
        // the 3430 and the 3410
        self.tape.medium.save_state(w)?;
        w.put(&self.tape.attention);
        w.put(&self.tape.pending);
        w.put(&self.tape.last);
        w.put(&self.tape.mode);
        self.tape3410.medium.save_state(w)?;
        w.put(&self.tape3410.attention);
        w.put(&self.tape3410.exception);
        w.put(&self.tape3410.check);
        w.put(&self.tape3410.sensed);
        w.put(&self.tape3410.mode);
        // the work station controllers, and their stations
        self.wsc.save_state(w);
        // the communications IOC's lines
        self.comm.save_state(w);
        w.put(&self.wake);
        w.put(&self.operations);
        w.put(&self.operations_seen);
        Ok(())
    }

    /// The state [`S38Channel::save_state`] wrote, over a channel the resume built as the IPL
    /// builds it (the same drives, actuators and controllers): refused by name where it does not
    /// fit.
    pub fn load_state(&mut self, r: &mut Reader) -> Result<(), StateError> {
        self.unit0.commands = Default::default();
        self.unit0.polls = r.get()?;
        self.unit0.attentions = r.get()?;
        self.sca = r.get()?;
        load_magazine(&mut self.magazine, r)?;
        self.disk.commands = Default::default();
        let (saved, here) = (r.u8()?, drives(&self.disk));
        if saved != here {
            return Err(r.error(&format!("the state has 62PC drives {}, this machine {}", named(saved), named(here))));
        }
        let dfc = r.bool()?;
        match (dfc, self.dfc.as_mut()) {
            (false, None) => {}
            (true, Some(d)) => load_dfc(d, r)?,
            (saved, _) => return Err(r.error(&format!("the state {} a 9332 and this machine {}", if saved { "has" } else { "has no" }, if saved { "has none" } else { "has one" }))),
        }
        let nfp = r.bool()?;
        match (nfp, self.nfp.as_mut()) {
            (false, None) => {}
            (true, Some(n)) => load_nfp(n, r)?,
            (saved, _) => return Err(r.error(&format!("the state {} a 3370 and this machine {}", if saved { "has" } else { "has no" }, if saved { "has none" } else { "has one" }))),
        }
        self.tape.medium.load_state(r).map_err(|e| StateError::new(format!("the 3430: {}", e.0)))?;
        self.tape.attention = r.get()?;
        self.tape.pending = r.get()?;
        self.tape.last = r.get()?;
        self.tape.mode = r.get()?;
        self.tape3410.medium.load_state(r).map_err(|e| StateError::new(format!("the 3410: {}", e.0)))?;
        self.tape3410.attention = r.get()?;
        self.tape3410.exception = r.get()?;
        self.tape3410.check = r.get()?;
        self.tape3410.sensed = r.get()?;
        self.tape3410.mode = r.get()?;
        self.wsc.load_state(r)?;
        self.comm.load_state(r)?;
        self.wake = r.get()?;
        self.operations = r.get()?;
        self.operations_seen = r.get()?;
        Ok(())
    }
}

/// Which 62PC drives the channel has, bit n - 1 for drive n: the state names them, the
/// resume's channel must have the same.
fn drives(disk: &crate::s38::Disk) -> u8 {
    disk.drives.iter().enumerate().filter(|(_, d)| d.is_some()).fold(0, |m, (i, _)| m | 1 << i)
}

/// The drives a [`drives`] mask names, as the refusals say them: "1, 2" or "none".
fn named(mask: u8) -> String {
    let n: Vec<String> = (0..8).filter(|i| mask >> i & 1 != 0).map(|i| (i + 1).to_string()).collect();
    if n.is_empty() {
        "none".to_string()
    } else {
        n.join(", ")
    }
}

fn load_dfc(d: &mut Dfc, r: &mut Reader) -> Result<(), StateError> {
    let disk = r.str()?;
    if disk != d.disk.name() {
        return Err(r.error(&format!("the state's disk subsystem is a {disk}, this machine's a {}", d.disk.name())));
    }
    d.iop = r.get()?;
    let n = r.count()?;
    if n != d.actuators.len() {
        return Err(r.error(&format!("the state's 9332 has {n} actuator(s), this machine's {}", d.actuators.len())));
    }
    for a in &mut d.actuators {
        let ou = r.u8()?;
        if ou != a.ou {
            return Err(r.error(&format!("the state's 9332 actuator is at OU {ou:02X}, this machine's at {:02X}", a.ou)));
        }
        a.commands = Default::default();
    }
    if d.has_second_iop() {
        d.iop2 = r.get()?;
    }
    Ok(())
}

fn load_nfp(n: &mut Nfp, r: &mut Reader) -> Result<(), StateError> {
    n.buffer = r.get()?;
    let count = r.count()?;
    if count != n.actuators.len() {
        return Err(r.error(&format!("the state has {count} 3370 actuator(s), this machine {}", n.actuators.len())));
    }
    for a in &mut n.actuators {
        let ou = r.u8()?;
        if ou != a.ou {
            return Err(r.error(&format!("the state's 3370 actuator is at OU {ou:02X}, this machine's at {:02X}", a.ou)));
        }
        let model = r.u8()?;
        if model != a.model.number() {
            return Err(r.error(&format!("the state's 3370 actuator at OU {ou:02X} is a model {model}, this machine's a model {}", a.model.number())));
        }
        a.commands = Default::default();
        a.sensed = r.get()?;
    }
    Ok(())
}

/// The 72MD: its records, the arm, the selection, and each diskette in the magazines -- its
/// place, its volume, its bytes and the file it is.  The files are written through, so between
/// two instructions a file holds what the diskette does once a grown record is written out
/// ([`Diskette::flush`], which [`flush_diskettes`] does before a save).
fn save_magazine(m: &Magazine, w: &mut Writer) -> Result<(), StateError> {
    w.put(&m.setups);
    w.put(&m.controls);
    w.put(&m.selected);
    w.put(&m.reads);
    w.put(&m.cylinder);
    w.count(m.diskettes.len());
    for d in &m.diskettes {
        w.u8(d.position);
        w.str(&d.volume);
        w.bytes(&d.bytes);
        w.put(&d.path().map(std::path::Path::to_path_buf));
    }
    Ok(())
}

/// The state [`save_magazine`] wrote: the magazines hold what the state names, each diskette's
/// file opened again (as the IPL opens it, its lock taken) and refused when it no longer holds
/// the diskette the state does; a diskette with no file is the state's bytes.
fn load_magazine(m: &mut Magazine, r: &mut Reader) -> Result<(), StateError> {
    m.setups = r.get()?;
    m.controls = r.get()?;
    m.selected = r.get()?;
    m.reads = r.get()?;
    m.cylinder = r.get()?;
    let n = r.count()?;
    // what the drive held lets its files go first: the state may name the same ones
    m.diskettes.clear();
    let mut held = Vec::with_capacity(n);
    for _ in 0..n {
        let position = r.u8()?;
        let volume = r.str()?;
        let bytes = r.bytes()?.to_vec();
        let path: Option<std::path::PathBuf> = r.get()?;
        let d = match &path {
            Some(p) => {
                let d = Diskette::open(position, p).map_err(|e| StateError::new(format!("the diskette the state has at position {position}: {e}")))?;
                if d.bytes != bytes {
                    return Err(StateError::new(format!("the diskette {} has changed since the state was saved (it is not the diskette {volume:?} the state holds)", p.display())));
                }
                d
            }
            None => Diskette { volume, ..Diskette::new(position, bytes) },
        };
        held.push(d);
    }
    m.diskettes = held;
    Ok(())
}

/// Each diskette's grown records written out, so its file is the diskette (before a save).
pub fn flush_diskettes(m: &mut Magazine) -> std::io::Result<()> {
    m.diskettes.iter_mut().try_for_each(Diskette::flush)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn blob(c: &S38Channel) -> Vec<u8> {
        let mut w = Writer::new();
        c.save_state(&mut w).unwrap();
        w.into_bytes()
    }

    /// A channel with something owed on each unit saves, and reads back over a channel built
    /// as the IPL builds it as the same bytes.
    #[test]
    fn a_channel_saves_and_reads_back_as_the_same_bytes() {
        let stations = Stations::shared();
        stations.lock().unwrap().declare((0x30, 1));
        let mut a = S38Channel { wsc: crate::s38_wsc::WorkStationControllers::new(vec![0x30], stations.clone()), ..Default::default() };
        a.unit0.attentions.push_back((0x52, 0x80));
        a.unit0.polls = 3;
        a.sca.ram2 = vec![0; 0x10000];
        a.sca.ram2[0x1800] = 0x17;
        a.sca.switches = [0x01, 0x02];
        a.magazine.selected = Selected::Position(4);
        a.magazine.cylinder = Some(9);
        a.magazine.diskettes.push(Diskette::new(1, vec![0x40; 512_512]));
        a.tape.attention = Some(0x0C);
        a.tape.pending.push_back([1; crate::s38_tape::Tape3430::SENSE_BYTES]);
        a.tape3410.exception = Some((0x40, 7));
        a.tape3410.check = Some((crate::s38_3410::Tape3410::COMMAND_REJECT, crate::s38_3410::Tape3410::FILE_PROTECTED));
        a.operations = 12;
        a.comm = crate::s38_comm::CommunicationsIoc::new(vec![0x22]);
        a.comm.priorities = vec![3, 2, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF];
        // a bound station's input (a station takes none without its LU-LU session), the
        // session saved with it
        stations.lock().unwrap().by_key.get_mut(&(0x30, 1)).unwrap().bound = true;
        assert!(stations.lock().unwrap().key((0x30, 1), vec![0x00, 0x00, 0xF1]));
        let bytes = blob(&a);
        let fresh = Stations::shared();
        fresh.lock().unwrap().declare((0x30, 1));
        let mut b = S38Channel { wsc: crate::s38_wsc::WorkStationControllers::new(vec![0x30], fresh.clone()), comm: crate::s38_comm::CommunicationsIoc::new(vec![0x22]), ..Default::default() };
        let mut r = Reader::new(&bytes, "S38C");
        b.load_state(&mut r).unwrap();
        r.finish().unwrap();
        assert_eq!(blob(&b), bytes);
        assert_eq!(b.tape3410.check, a.tape3410.check, "the unit check waits for its sense");
        assert_eq!(b.magazine.diskettes.len(), 1);
        assert_eq!(fresh.lock().unwrap().by_key[&(0x30, 1)].input.len(), 1, "the station's input waits for the read");
        assert!(fresh.lock().unwrap().by_key[&(0x30, 1)].bound, "the session is saved");
    }

    /// A state with a 62PC drive is refused over a channel without one, and one with a 9332 over
    /// a channel with none, each by name.
    #[test]
    fn a_state_over_other_drives_is_refused_by_name() {
        let mut a = S38Channel::default();
        a.disk.drives[0] = Some(crate::s38::DiskImage { path: None, bytes: Vec::new(), held: None });
        let bytes = blob(&a);
        let e = S38Channel::default().load_state(&mut Reader::new(&bytes, "S38C")).unwrap_err();
        assert!(e.0.contains("62PC drives 1, this machine none"), "{}", e.0);
        // the same count, other drives: 1 and 3 saved, 1 and 2 here
        a.disk.drives[2] = Some(crate::s38::DiskImage { path: None, bytes: Vec::new(), held: None });
        let bytes = blob(&a);
        let mut b = S38Channel::default();
        b.disk.drives[0] = Some(crate::s38::DiskImage { path: None, bytes: Vec::new(), held: None });
        b.disk.drives[1] = Some(crate::s38::DiskImage { path: None, bytes: Vec::new(), held: None });
        let e = b.load_state(&mut Reader::new(&bytes, "S38C")).unwrap_err();
        assert!(e.0.contains("62PC drives 1, 3, this machine 1, 2"), "{}", e.0);
        let a = S38Channel { dfc: Some(Dfc::default()), ..Default::default() };
        let bytes = blob(&a);
        let e = S38Channel::default().load_state(&mut Reader::new(&bytes, "S38C")).unwrap_err();
        assert!(e.0.contains("has a 9332"), "{}", e.0);
        // a 9335's state over a 9332 at the same OUs
        let a = S38Channel { dfc: Some(Dfc { disk: crate::s38_9332::Disk::D9335, ..Dfc::default() }), ..Default::default() };
        let bytes = blob(&a);
        let mut b = S38Channel { dfc: Some(Dfc::default()), ..Default::default() };
        let e = b.load_state(&mut Reader::new(&bytes, "S38C")).unwrap_err();
        assert!(e.0.contains("the state's disk subsystem is a 9335, this machine's a 9332"), "{}", e.0);
        let mut b = S38Channel { dfc: Some(Dfc { disk: crate::s38_9332::Disk::D9335, ..Dfc::default() }), ..Default::default() };
        b.load_state(&mut Reader::new(&bytes, "S38C")).unwrap();
    }

    /// A 3370's attachment buffer and its actuators' sense go through a snapshot (their command
    /// logs do not: [`crate::s38::CommandLog`]); a state
    /// with a 3370 is refused over a channel without one, one whose actuators are elsewhere, and
    /// one whose actuators are the other model.
    #[test]
    fn a_3370_goes_through_a_snapshot() {
        use crate::s38_3370::{Actuator, Model};
        use crate::s38_9332::BlockImage;
        let of = |model: Model, ous: &[u8]| Nfp { actuators: ous.iter().map(|&ou| Actuator::new(ou, model, BlockImage::default())).collect(), ..Default::default() };
        let nfp = |ous: &[u8]| of(Model::One, ous);
        let mut a = S38Channel { nfp: Some(nfp(&[0xC0, 0xC1])), ..Default::default() };
        let n = a.nfp.as_mut().unwrap();
        n.buffer.insert(0x1D, [1, 2, 3, 4, 5, 6, 7, 8]);
        n.actuators[1].commands.push((0x69, [0, 0x53, 0, 0, 0, 0]));
        n.actuators[1].sensed = [3, 0x40, 0x40, 0x40];
        let bytes = blob(&a);
        let mut b = S38Channel { nfp: Some(nfp(&[0xC0, 0xC1])), ..Default::default() };
        b.load_state(&mut Reader::new(&bytes, "S38C")).unwrap();
        let n = b.nfp.as_ref().unwrap();
        assert_eq!(n.buffer[&0x1D], [1, 2, 3, 4, 5, 6, 7, 8]);
        assert!(n.actuators[1].commands.is_empty(), "the command log is not state");
        assert_eq!(n.actuators[1].sensed, [3, 0x40, 0x40, 0x40], "the last sense, for Read Attachment Sense");
        let e = S38Channel::default().load_state(&mut Reader::new(&bytes, "S38C")).unwrap_err();
        assert!(e.0.contains("has a 3370"), "{}", e.0);
        let mut c = S38Channel { nfp: Some(nfp(&[0xC0, 0xC2])), ..Default::default() };
        let e = c.load_state(&mut Reader::new(&bytes, "S38C")).unwrap_err();
        assert!(e.0.contains("at OU C1, this machine's at C2"), "{}", e.0);
        // a model 1's state over model 2 actuators at the same OUs
        let mut d = S38Channel { nfp: Some(of(Model::Two, &[0xC0, 0xC1])), ..Default::default() };
        let e = d.load_state(&mut Reader::new(&bytes, "S38C")).unwrap_err();
        assert!(e.0.contains("at OU C0 is a model 1, this machine's a model 2"), "{}", e.0);
    }

    /// The units' command logs stay out of the state, so it does not grow with the disk
    /// operations a run has made (#391): a channel whose 62PC and OU 00 took many commands saves
    /// the same state as one that took none, and the resume starts their logs empty.
    #[test]
    fn the_command_logs_are_not_state() {
        let empty = blob(&S38Channel::default());
        let mut a = S38Channel::default();
        for i in 0..10_000u32 {
            a.disk.commands.push((0x11, 0x02, [0, 0, 0, (i >> 16) as u8, (i >> 8) as u8, i as u8]));
            a.unit0.commands.push((0x10, [0; 6]));
        }
        assert_eq!(blob(&a), empty);
        let mut b = S38Channel::default();
        b.disk.commands.push((0x11, 0x01, [0; 6]));
        b.load_state(&mut Reader::new(&empty, "S38C")).unwrap();
        assert!(b.disk.commands.is_empty() && b.disk.commands.taken() == 0);
    }

    /// A diskette's file is opened again at the resume, and refused once it holds another
    /// diskette than the state does.
    #[test]
    fn a_diskette_file_written_since_is_refused() {
        let dir = std::env::temp_dir().join(format!("s38-state-dkt-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("d.imd");
        use solstice_formats::imd;
        std::fs::write(&path, imd::blank(imd::Format::TwoD512, "IMD 1.18: 01/01/2026 00:00:00\r\n").encode()).unwrap();
        let mut a = S38Channel::default();
        a.magazine.diskettes.push(Diskette::open(2, &path).unwrap());
        let bytes = blob(&a);
        // the drive lets the file go, as the snapshot's machine stopping does
        a.magazine.diskettes.clear();
        let mut b = S38Channel::default();
        b.load_state(&mut Reader::new(&bytes, "S38C")).unwrap();
        assert_eq!(b.magazine.diskettes[0].path(), Some(path.as_path()));
        b.magazine.diskettes.clear();
        // the file written since, by another run
        let mut d = Diskette::open(2, &path).unwrap();
        assert!(d.write(1, 0, 1, &[0x5A; 512]).unwrap());
        drop(d);
        let e = S38Channel::default().load_state(&mut Reader::new(&bytes, "S38C")).unwrap_err();
        assert!(e.0.contains("has changed since the state was saved"), "{}", e.0);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
