//! List the IML loads of a V3R2 install tape (`.tap`) and write the three a D IPL places.
//!
//! `cargo run -p solstice-media --example imltape -- media/V3R2-2924/os400_v3r2master.tap [OUTDIR]`
fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let mut f = solstice_media::v3r2::ImlFile::open(std::path::Path::new(&a[0])).expect("a V3R2 install tape");
    println!("labelled {} volume {:?}; QFILEIML {} blocks, {} loads", f.labelled, f.volume, f.block_count(), f.loads.len());
    for (id, what) in solstice_media::v3r2::IML_LOADS {
        let v = f.load(id).expect("the load");
        println!("{id:08X} {} bytes: {what}", v.len());
        if let Some(dir) = a.get(1) {
            std::fs::write(format!("{dir}/{id:08x}.load"), &v).unwrap();
        }
    }
}
