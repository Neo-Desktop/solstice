//! Place a load source the way an IPL does, derive every hook attachment point from the copy
//! placed, and print each role's site, rule, operands and matched words (and each function
//! role's ranges) as one JSON object: a form two derivations can be compared in.  The sites in
//! the code the link loader pages in (an A or B copy's) go to the standard error, with the
//! derivation's other lines.
//!
//!     cargo run --release -p solstice-system --example hooks_dump -- NAME DISC.iso|TAPE.tap [CACHE]
//!     cargo run --release -p solstice-system --example hooks_dump -- NAME DASD.img a|b [CACHE]

use solstice_machine_ppcas::PowerPcMachine;
use std::path::Path;

use solstice_environment::Environment;
use solstice_environment::placement::{Declaration, MachineEnvironment};
use solstice_formats::json;
use solstice_machine_ppcas::machine::Machine;
use solstice_media::loadsource::LoadSourceDirectory;
use solstice_media::medium::{Directory, ObjectDirectory, TapeDirectory};
use solstice_media::profile::{self, Kind};
use solstice_system::chassis::{ChassisDeclaration, MainStore, Placing};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let (name, path) = (&args[1], Path::new(&args[2]));
    let side = args.get(3).map(String::as_str).filter(|s| matches!(*s, "a" | "b")).unwrap_or("");
    let cache = args.iter().skip(3).find(|a| !matches!(a.as_str(), "a" | "b")).map_or_else(
        || std::env::temp_dir().join("hooks_dump_cache"),
        std::path::PathBuf::from,
    );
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
    let mut env = Environment::new(
        prof,
        Declaration {
            main_store_mb: 128,
            main_store_cards: vec![128],
            ipl_parameters: Some(
                [(0x00, (1, 0x02)), (0x01, (1, 0x00)), (0x15, (1, 0x02)), (0x16, (1, ipl_type)), (0x1A, (2, 0x0000))]
                    .into_iter()
                    .collect(),
            ),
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
    )
    .expect("the environment");
    let mut m = Machine::new(0);
    let mut ch = MainStore::new(decl);
    ch.map_main_store(&mut m).expect("main store");
    let directory: Box<dyn ObjectDirectory> = if !side.is_empty() {
        Box::new(LoadSourceDirectory::new(path, side, Some(&cache)).expect("the load source"))
    } else if args[2].ends_with(".tap") {
        Box::new(TapeDirectory::new(path, Some(&cache)).expect("the tape"))
    } else {
        Box::new(Directory::new(path, Some(&cache)).expect("the disc"))
    };
    let img = if side.is_empty() { String::new() } else { args[2].clone() };
    let mut lines = Vec::new();
    let placed = env.place(
        &mut Placing { store: &mut ch, m: &mut m },
        directory.as_ref(),
        &img,
        side,
        &ipl_type.to_string(),
        &cache,
        Some(1),
        None,
        &mut |line| lines.push(line.to_string()),
    );
    // the sites in the code the link loader pages in (an A or B copy's load source)
    // the linked sites are an IPL type C's; a dump of an installed copy derives them as one would
    let linked_as = if side.is_empty() { "D" } else { "C" };
    let placed = placed.and_then(|()| env.arm_linked_sites(&mut m, &img, linked_as, &mut |line| lines.push(line.to_string())));
    for line in lines.iter().filter(|l| l.starts_with("-- HOOKS") || l.starts_with("-- IMAGE") || l.ends_with("(linked code, declared patch)")) {
        eprintln!("{name}: {line}");
    }
    let mut out = json::Object::new();
    if let Err(e) = placed {
        out.set("STOP", e.0.as_str());
        println!("{}", json::Value::Object(json::Object::new().with(name, json::Value::Object(out))).dump());
        return;
    }
    for (role, s) in &env.found {
        let words: Vec<String> = s.span.1.iter().map(|w| format!("{w:08x}")).collect();
        let text = format!("{:#x} {} {} span {:#x} {}", s.real, s.rule, s.operands(), s.span.0, words.join(" "));
        out.set(role, text.as_str());
    }
    let symbols = env.symbols.as_ref().expect("the placed symbols");
    for role in prof.of_kind(Kind::Function) {
        let ranges: Vec<String> = symbols
            .ranges_with_objects(role.symbol.as_deref().unwrap_or(""))
            .iter()
            .map(|(lo, hi, _)| format!("{lo:#x}..{hi:#x}"))
            .collect();
        out.set(&role.name, format!("fn {}", ranges.join(" ")).as_str());
    }
    println!("{}", json::Value::Object(json::Object::new().with(name, json::Value::Object(out))).dump());
}
