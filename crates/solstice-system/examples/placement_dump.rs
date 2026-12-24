//! Place a load source into a machine the way an IPL does and print what landed where: a form
//! two placements can be compared in.
//!
//!     cargo run --release -p solstice-system --example placement_dump -- DISC.iso|TAPE.tap
//!     cargo run --release -p solstice-system --example placement_dump -- DASD.img a|b

use solstice_machine_ppcas::PowerPcMachine;
use std::path::Path;

use solstice_environment::placement::{Declaration, Image, MachineEnvironment, Placement};
use solstice_formats::sha256;
use solstice_machine_ppcas::machine::Machine;
use solstice_system::chassis::{ChassisDeclaration, Guest, MainStore, Placing};
use solstice_media::loadsource::LoadSourceDirectory;
use solstice_media::medium::{Directory, ObjectDirectory, TapeDirectory};
use solstice_media::profile;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let side = args.get(2).map(String::as_str).unwrap_or("");
    let path = Path::new(&args[1]);
    let prof = profile::default();
    let ipl_type = match side {
        "a" => 0,
        "b" => 1,
        _ => 3,
    };
    let decl = ChassisDeclaration {
        main_store_mb: 128,
        instruction_rate: 51_200_000,
        processor_version: 0x0033_0000,
        processor_id: 0,
        model: "150".to_string(),
        feature: "2270".to_string(),
        map_main_store_whole: true,
        stop_out_of_bounds: true,
        nv_dir: None,
        persist_nv: false,
        nv_file: "sp-nvram.json".to_string(),
    };
    let mut p = Placement::new(
        Image::from_profile(prof).expect("the image"),
        Declaration {
            main_store_mb: 128,
            main_store_cards: vec![128],
            ipl_parameters: Some([(0x00, (1, 0x02)), (0x01, (1, 0x00)), (0x15, (1, 0x02)), (0x16, (1, 0x03)), (0x1A, (2, 0x0000))].into_iter().collect()),
            ipl_type: Some(ipl_type),
            keylock: Some(2),
            load_source_bus: Some(0),
            load_source_unit: Some(1),
            load_source_device: None,
            environment: MachineEnvironment::Simulator,
            console_mode: Some(1),
            processor_counter: Some(-1),
            model: "150".to_string(),
            feature: "2270".to_string(),
            hardware_model: None,
            time_base_rate: None,
        },
    );
    let mut m = Machine::new(0);
    let mut ch = MainStore::new(decl);
    println!("main store {:?}", ch.map_main_store(&mut m));
    let directory: Box<dyn ObjectDirectory> = if !side.is_empty() {
        Box::new(LoadSourceDirectory::new(path, side, None).expect("the load source"))
    } else if args[1].ends_with(".tap") {
        Box::new(TapeDirectory::new(path, None).expect("the tape"))
    } else {
        Box::new(Directory::new(path, None).expect("the disc"))
    };
    p.place_objects(&mut Placing { store: &mut ch, m: &mut m }, directory.as_ref()).expect("placement");
    for line in directory.lines() {
        println!("LOADSRC| {}", line.replace(&args[1], "IMG"));
    }
    for (label, base, size, why) in &p.objects {
        let data = m.read_real(*base, *size as usize).expect("placed storage reads");
        println!("object {label} base={base:#x} size={size:#x} why={why} sha={}", sha256::hex_digest(&data));
    }
    match p.hypervisor_area(&Placing { store: &mut ch, m: &mut m }) {
        Ok(hv) => println!("hv area={:#x} parameters={:#x} vpd={:#x} holder={} {:#x}..{:#x}", hv.area, hv.parameters, hv.vpd, hv.holder, hv.base, hv.end),
        Err(e) => {
            println!("NOT ONE IMAGE {e}");
            return;
        }
    }
    p.declare_ipl(&mut Placing { store: &mut ch, m: &mut m }, false).expect("the IPL declaration");
    let block = p.ipl_parameters().unwrap();
    let at = p.declare_ipl_parameters(&mut Placing { store: &mut ch, m: &mut m }).expect("the parameter block");
    println!("ipl at={at:#x} type={:?} keylock={:?} block={:?}", p.ipl.ipl_type, p.ipl.keylock, block);
    println!("ipl bytes {}", sha256::hex(&Guest::read_real(&m, at, 0x20).unwrap()));
    let vpd = p.declare_vpd(&mut Placing { store: &mut ch, m: &mut m }).expect("the VPD").expect("declared");
    println!("vpd area={:#x} model={} feature={} bytes={}", vpd.area, vpd.model, vpd.feature, sha256::hex(&Guest::read_real(&m, vpd.area, 0x40).unwrap()));
    println!("size {:?}", p.declare_main_store_size(&mut Placing { store: &mut ch, m: &mut m }).map_err(|e| e.to_string()));
    println!("cards {:?}", p.declare_main_store_cards(&mut Placing { store: &mut ch, m: &mut m }).map_err(|e| e.to_string()));
    println!("asset records {:?}", p.asset_records(&Placing { store: &mut ch, m: &mut m }));
    let lay = p.layout().clone();
    for (what, real, n) in [("counter", lay.processor_counter, 8), ("env", lay.environment_mode_byte, 1), ("console", lay.console_mode_byte, 1)] {
        println!("{what} {}", sha256::hex(&Guest::read_real(&m, real, n).unwrap()));
    }
    let whole = m.read_real(0, 128 << 20).unwrap();
    println!("main store sha={}", sha256::hex_digest(&whole));
}
