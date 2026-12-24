//! Print a TOML file as one line per value, `path = kind:value`, in the document's order:
//! a form two readers of the same file can be compared in.
//!
//!     cargo run -p solstice-formats --example toml_dump -- FILE.toml

use solstice_formats::toml::{self, Table, Value};

fn dump(path: &str, v: &Value) {
    match v {
        Value::Table(t) => table(path, t),
        Value::Array(a) => {
            println!("{path} = array:{}", a.len());
            for (i, item) in a.iter().enumerate() {
                dump(&format!("{path}[{i}]"), item);
            }
        }
        Value::String(s) => println!("{path} = string:{s:?}"),
        Value::Integer(n) => println!("{path} = integer:{n}"),
        Value::Float(f) => println!("{path} = float:{f:?}"),
        Value::Boolean(b) => println!("{path} = boolean:{b}"),
        Value::Datetime(d) => println!("{path} = datetime:{d}"),
    }
}

fn table(path: &str, t: &Table) {
    println!("{path} = table:{}", t.len());
    for (key, value) in t.iter() {
        dump(&format!("{path}/{key}"), value);
    }
}

fn main() {
    let path = std::env::args().nth(1).expect("usage: toml_dump FILE.toml");
    let text = std::fs::read_to_string(&path).expect("the file reads");
    match toml::parse(&text) {
        Ok(t) => table("", &t),
        Err(e) => {
            println!("ERROR");
            eprintln!("{path}: {e}");
            std::process::exit(1);
        }
    }
}
