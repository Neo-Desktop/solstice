//! Write a factory store the way a new machine directory gets one and print the file.
//!
//!     cargo run -p solstice-system --example nv_dump -- SERIAL UNIQUE_ID MODEL FEATURE OUT.json

use std::path::Path;

use solstice_formats::json;
use solstice_system::chassis;

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let out = Path::new(&a[5]);
    let done = chassis::factory_nv(&a[1], &a[2], &a[3], &a[4]).and_then(|records| {
        chassis::write_nv(out, &records, &[("source", json::Value::from("declared by `solstice init`"))])
    });
    match done {
        Ok(_) => {
            println!("{}", std::fs::read_to_string(out).expect("the store reads"));
            let back = chassis::read_nv(out).expect("the store parses");
            let hex = |b: [u8; 6]| b.iter().map(|x| format!("{x:02x}")).collect::<String>();
            println!("unique {}", chassis::unique_id_of(&back).map_or("-".to_string(), hex));
        }
        Err(e) => println!("REFUSED {e}"),
    }
}
