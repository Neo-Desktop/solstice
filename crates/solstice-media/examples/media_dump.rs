//! Print what a medium holds, one line per fact, in a form two readers of the same medium can
//! be compared in: the load source's build label, then every object with the SHA-256 of its
//! bytes as a placement reads them.
//!
//!     cargo run --release -p solstice-media --example media_dump -- DISC.iso | TAPE.tap
//!     cargo run --release -p solstice-media --example media_dump -- --load-source DASD.img a|b
//!     cargo run --release -p solstice-media --example media_dump -- --digests NAME DASD.img [ab]
//!     cargo run --release -p solstice-media --example media_dump -- --against DASD.img a|b DISC.iso
//!
//! With SOLSTICE_DUMP_SYMBOLS=DIR every object's function table is built too, and kept in DIR.

use std::path::Path;

use solstice_formats::sha256;
use solstice_media::loadsource::{self, LoadSourceDirectory};
use solstice_media::profile;
use solstice_media::medium::{self, Directory, ObjectDirectory, TapeDirectory};
use solstice_media::symbols::FunctionTable;

fn objects(d: &dyn ObjectDirectory) {
    println!("describe {}", d.describe());
    for o in d.objects() {
        let data = match d.read(o) {
            Ok(data) => format!("{} {}", data.len(), sha256::hex_digest(&data)),
            Err(e) => format!("ERROR {e}"),
        };
        println!(
            "object {} off={:#x} len={:#x} load={:#x} compressed={} date={} time={} -> {data}",
            o.obj_id, o.byte_off, o.byte_len, o.load_addr, o.compressed, o.date, o.time
        );
    }
    if d.cache_dir().is_some() {
        for o in d.objects() {
            match FunctionTable::load(d, o) {
                Ok(t) => println!(
                    "symbols {} rows={} descriptors={} first={} last={}",
                    o.obj_id,
                    t.len(),
                    t.formats.line(),
                    t.rows.first().map_or("-", |r| r.name.as_str()),
                    t.rows.last().map_or("-", |r| r.name.as_str())
                ),
                Err(e) => println!("symbols {} ERROR {e}", o.obj_id),
            }
        }
    }
    for addr in [0u64, 0x1000, 0x8000_0000, 0x9102_0000, 0x9a00_1000, 0xf700_1000, 0xffff_ffff] {
        println!("covering {addr:#x} {}", d.covering(addr).map_or("-", |o| o.obj_id.as_str()));
    }
}

fn symbol_cache() -> Option<std::path::PathBuf> {
    std::env::var_os("SOLSTICE_DUMP_SYMBOLS").map(Into::into)
}

fn load_source(path: &Path, side: &str) {
    let cache = symbol_cache();
    let d = match LoadSourceDirectory::new(path, side, cache.as_deref()) {
        Ok(d) => d,
        Err(e) => return println!("REFUSED {e}"),
    };
    println!("version {:?}", d.version);
    for (seg, extents) in &d.directory {
        for x in extents {
            println!("segment {seg:#04x} +{:#x} length={:#x} base={:#x}", x.start, x.length, x.base);
        }
    }
    for (lid, l) in &d.lids.in_segments {
        println!("lid {lid:08x} segment={:#04x} off={:#x} size={:#x} sector={:#x}", l.segment, l.offset, l.size, l.first_sector);
    }
    for lid in &d.lids.elsewhere {
        println!("lid {lid:08x} kept outside any segment");
    }
    for (label, size, real) in &d.table {
        println!("table {label} size={size:#x} real={real:#x}");
    }
    for line in d.lines() {
        println!("LOADSRC| {line}");
    }
    let placed: Vec<_> = d.objects().iter().filter_map(|o| Some((o.obj_id.clone(), d.segment(&o.obj_id), d.read(o).ok()?))).collect();
    match loadsource::check_description(&placed, d.side, profile::default()) {
        Ok(lines) => lines.iter().for_each(|l| println!("LOADSRC| {l}")),
        Err(e) => println!("DESCRIPTION REFUSED {e}"),
    }
    objects(&d);
    // the copies as a placement names them: each keyed by where the placed side keeps it
    match d.copies().map(Option::unwrap_or_default).and_then(|copies| solstice_media::symbols::copy_tables(&d, copies, cache.as_deref())) {
        Ok(tables) => {
            for (oid, t, at) in tables {
                let name = |r: Option<&solstice_media::symbols::Row>| r.map_or("-".to_string(), |r| r.name.clone());
                println!("copy {oid} at={at:#x} rows={} first={} last={}", t.len(), name(t.rows.first()), name(t.rows.last()));
            }
        }
        Err(e) => println!("copy ERROR {e}"),
    }
    for (label, real, size) in d.real_objects() {
        let got = d.read_real(real + size / 2, 16).map_or_else(|e| format!("ERROR {e}"), |b| sha256::hex(&b));
        println!("real {label} {real:#x}+{size:#x} mid16={got}");
    }
}

/// One line per object of each copy of the load source: `NAME side object A-key sha256`, the
/// bytes as a placement reads them.
fn digests(name: &str, path: &Path, sides: &str) {
    for side in sides.chars().map(|c| c.to_string()) {
        let d = match LoadSourceDirectory::new(path, &side, None) {
            Ok(d) => d,
            Err(e) => {
                println!("{name} {side} REFUSED {e}");
                continue;
            }
        };
        for o in d.objects() {
            let data = d.read(o).map_or_else(|e| format!("ERROR {e}"), |b| sha256::hex_digest(&b));
            println!("{name} {side} {} {:#x} {data}", o.obj_id, o.load_addr);
        }
    }
}

/// Per object of the load source's `side` copy, how many 4096-byte pages differ from the
/// install disc's object of the same id.
fn against(path: &Path, side: &str, iso: &Path) {
    let (d, disc) = match (LoadSourceDirectory::new(path, side, None), Directory::new(iso, None)) {
        (Ok(d), Ok(disc)) => (d, disc),
        (Err(e), _) | (_, Err(e)) => return println!("REFUSED {e}"),
    };
    for line in d.lines() {
        println!("LOADSRC| {line}");
    }
    for o in d.objects() {
        let (Ok(mine), Ok(theirs)) = (d.read(o), disc.get(&o.obj_id).and_then(|t| disc.read(t))) else {
            println!("{} not on both", o.obj_id);
            continue;
        };
        let pages = (mine.len().max(theirs.len()) + 0xfff) / 0x1000;
        let page = |b: &[u8], i: usize| b.get(i * 0x1000..((i + 1) * 0x1000).min(b.len())).unwrap_or(&[]).to_vec();
        let differ: Vec<String> = (0..pages).filter(|i| page(&mine, *i) != page(&theirs, *i)).map(|i| format!("{:#x}", i * 0x1000)).collect();
        println!("{} {:#x} bytes, the disc's {:#x}: {} of {pages} pages differ {}", o.obj_id, mine.len(), theirs.len(), differ.len(), differ.join(" "));
    }
}

fn main() {
    let arg = std::env::args().nth(1).expect("usage: media_dump DISC.iso | TAPE.tap | --load-source DASD.img a|b");
    if arg == "--load-source" {
        let args: Vec<String> = std::env::args().skip(2).collect();
        return load_source(Path::new(&args[0]), &args[1]);
    }
    if arg == "--against" {
        let args: Vec<String> = std::env::args().skip(2).collect();
        return against(Path::new(&args[0]), &args[1], Path::new(&args[2]));
    }
    if arg == "--digests" {
        let args: Vec<String> = std::env::args().skip(2).collect();
        return digests(&args[0], Path::new(&args[1]), args.get(2).map_or("ab", String::as_str));
    }
    let path = Path::new(&arg);
    let cache = symbol_cache();
    if arg.ends_with(".tap") || arg.ends_with(".aws") {
        match TapeDirectory::new(path, cache.as_deref()) {
            Ok(d) => {
                println!("tape volume={} file={} records={} size={}", d.volume, d.load_source.0, d.records.len(), d.load_source.2);
                println!("build {}", d.build_label.as_deref().unwrap_or("(none)"));
                objects(&d);
            }
            Err(e) => println!("REFUSED {e}"),
        }
        return;
    }
    println!("disc ok={:?} volume={}", medium::check_disc(path).is_ok(), medium::volume_id(path));
    match Directory::new(path, cache.as_deref()) {
        Ok(d) => {
            println!("load_source {} base={:#x} size={}", d.load_source.0, d.load_source.1, d.load_source.2);
            println!("build {}", d.build_label.as_deref().unwrap_or("(none)"));
            objects(&d);
        }
        Err(e) => println!("REFUSED {e}"),
    }
}
