//! Disassemble a 68000 image, a linear sweep: `dis FILE BASE [START [END]]`, numbers in hex.
//! `BASE` is the address of the file's first byte (give a base below the link address to skip
//! a header: a load with a 0x40-byte header linked at 0x8000 has base 7fc0).

use solstice_cpu_m68k::{decode, Text};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let hex = |n: usize| {
        args.get(n)
            .map(|s| u32::from_str_radix(s.trim_start_matches("0x"), 16).expect("a hex number"))
    };
    let (Some(file), Some(base)) = (args.first(), hex(1)) else {
        eprintln!("usage: dis FILE BASE [START [END]]   (hex)");
        std::process::exit(2);
    };
    let image = std::fs::read(file).expect("the image");
    let end = hex(3).unwrap_or(base + image.len() as u32);
    let word = |a: u32| {
        let o = a.wrapping_sub(base) as usize;
        image
            .get(o..o + 2)
            .map_or(0, |b| u16::from_be_bytes([b[0], b[1]]))
    };
    let mut pc = hex(2).unwrap_or(base) & !1;
    while pc < end {
        let i = decode(pc, word);
        let words: Vec<String> = (0..i.len / 2)
            .map(|k| format!("{:04x}", word(pc + 2 * k)))
            .collect();
        println!("{pc:06x}  {:<25} {}", words.join(" "), Text(&i));
        pc += i.len;
    }
}
