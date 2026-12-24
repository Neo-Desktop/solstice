//! The CISC machine's snapshot of its processor: the processor's state
//! (`solstice_cpu_impi::system::state::State`, in the state file's encoding) as the `IMPI`
//! section of the system's state file, read back at a resume ([`save`], [`load`]), or examined
//! offline ([`offline`], `solstice report`).  The wait census ([`crate::Census`]) has its own
//! section.

use solstice_cpu_impi::system::observe::Observer;
use solstice_cpu_impi::system::state::State;
use solstice_cpu_impi::system::{Bus, NoBus, SysImpi};
use solstice_formats::state::{Reader, StateError, Writer};

/// The processor's state (taken between two instructions), written.
pub fn save<B: Bus, O: Observer>(cpu: &SysImpi<B, O>, w: &mut Writer) {
    w.put(&cpu.state());
}

/// The state [`save`] wrote, read whole.
fn read(r: &mut Reader) -> Result<State, StateError> {
    let state = r.get()?;
    r.finish()?;
    Ok(state)
}

/// The state [`save`] wrote, over `cpu` (built over a main store of the same size).
pub fn load<B: Bus, O: Observer>(cpu: &mut SysImpi<B, O>, r: &mut Reader) -> Result<(), StateError> {
    cpu.restore(read(r)?)
}

/// A snapshot's processor read for examination only (no bus, no run).
pub fn offline(r: &mut Reader) -> Result<SysImpi<NoBus>, StateError> {
    let state = read(r)?;
    let mut cpu = SysImpi::from_image(vec![0; state.ram.len()], state.hlic, NoBus);
    cpu.restore(state)?;
    Ok(cpu)
}

#[cfg(test)]
mod tests {
    use super::*;

    use solstice_cpu_impi::address::{Frame, RealAddress, Step};
    use solstice_cpu_impi::system::{HlicLayout, Inbound, Posted};

    fn blob<B: Bus, O: Observer>(cpu: &SysImpi<B, O>) -> Vec<u8> {
        let mut w = Writer::new();
        save(cpu, &mut w);
        w.into_bytes()
    }

    fn layout() -> HlicLayout {
        HlicLayout { hash_table: RealAddress::new(0x8000), hash_entries: 64, spare_messages: RealAddress::new(0x9000), frame_word_shift: 0 }
    }

    #[test]
    fn a_processor_saves_and_reads_back_as_the_same_bytes() {
        let mut a = SysImpi::from_image(vec![0; 1 << 20], layout(), NoBus);
        a.cpu.b[3] = 0xA001_C700_0200;
        a.cpu.steps = 12345;
        a.cpu.mem.put(RealAddress::new(0x4000), &[1, 2, 3, 4]);
        a.cpu.mem.set_tag(RealAddress::new(0x4000), true);
        a.cpu.chg.insert(Frame::new(70));
        a.cpu.clock.it2 = Some(1 << 40);
        a.post(Posted { due: Step(9), what: Inbound::Message { unit: 1, function: 2, src: 3, ua: 4, data: Some([5; 12]) } });
        let bytes = blob(&a);
        let b = offline(&mut Reader::new(&bytes, "IMPI")).unwrap();
        assert_eq!(blob(&b), bytes);
        assert_eq!(b.state(), a.state());
        assert_eq!(b.cpu.steps, 12345);
        assert!(b.cpu.mem.tag(RealAddress::new(0x4000)));
        assert_eq!(&b.cpu.mem.ram()[0x4000..0x4004], &[1, 2, 3, 4]);
    }

    #[test]
    fn the_processor_trait_writes_and_reads_the_sections_encoding() {
        use solstice_processor::Processor;
        let mut a = SysImpi::from_image(vec![0; 1 << 20], layout(), NoBus);
        a.cpu.b[5] = 0x8000_0012_3400;
        a.cpu.mem.put(RealAddress::new(0x6000), &[9, 8, 7]);
        a.cpu.mem.set_tag(RealAddress::new(0x6000), true);
        a.post(Posted { due: Step(3), what: Inbound::Message { unit: 1, function: 0x5D, src: 0, ua: 0, data: None } });
        let mut w = Writer::new();
        a.save_state(&mut w);
        a.save_store(&mut w);
        let bytes = w.into_bytes();
        assert_eq!(bytes, blob(&a), "save_state then save_store is the IMPI section");
        let mut b = SysImpi::from_image(vec![0; 1 << 20], layout(), NoBus);
        let mut r = Reader::new(&bytes, "CPU_");
        b.load_state(&mut r).unwrap();
        b.load_store(&mut r).unwrap();
        r.finish().unwrap();
        assert_eq!(b.state(), a.state());
        assert!(b.cpu.mem.tag(RealAddress::new(0x6000)), "the store's load keeps the state's tags");
    }

    #[test]
    fn a_snapshot_of_another_main_store_size_is_refused() {
        let a = SysImpi::from_image(vec![0; 1 << 20], layout(), NoBus);
        let mut b = SysImpi::from_image(vec![0; 2 << 20], layout(), NoBus);
        let bytes = blob(&a);
        assert!(load(&mut b, &mut Reader::new(&bytes, "IMPI")).unwrap_err().0.contains("main store"));
    }

    #[test]
    fn a_snapshot_with_bytes_past_its_end_is_refused() {
        let a = SysImpi::from_image(vec![0; 1 << 20], layout(), NoBus);
        let mut bytes = blob(&a);
        bytes.push(0);
        assert!(offline(&mut Reader::new(&bytes, "IMPI")).is_err());
    }
}
