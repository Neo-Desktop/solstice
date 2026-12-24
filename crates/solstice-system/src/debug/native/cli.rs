//! `solstice debug MACHINE [--json] REQUEST...`: one request to the native API of the machine
//! running in MACHINE, found by its session's `debug.port` and `debug.token`; the answer printed
//! as one JSON line (`--json`) or a short text, the exit status 0 when it is `ok`, 1 when it is
//! not (or the endpoint cannot be reached), 2 on a usage error.
//!
//! The words name the op (`break add` is `break.add`, `object-at` is `object-at`) and the flags
//! its arguments (`--until-return` is `until_return`): a flag followed by a word takes it as its
//! value, else it is `true`.  Numbers follow [`crate::debug::numbers`]: an address, offset or
//! value is hex, `0x` optional (`--ea 8000000000400100`, `registers write r3=10`; sent as text
//! for the endpoint to read so), a count decimal (`--count 30`, sent as an integer) or hex with
//! `0x`; `--args JSON` adds an object's members.
//! A few ops take words: register names (`registers pc lr`), a breakpoint's number
//! (`break remove 3`), an effective address (`translate 0x...`); `raw JSON` sends a request as
//! written.  The attachment outlives the call: `attach`, then any number of calls, then `detach`.

use solstice_host::fs::Duplicate;
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::time::Duration;

use solstice_formats::json::{self, Object, Value};

use crate::debug::discovery::{self, Endpoint};

/// The usage line.
pub const USAGE: &str = "debug DIR [--json] attach [--pause] [--take-over] [--timeout S] | detach | status | pause [--no-wait] | continue [--wait] [--timeout S] | wait [--timeout S] \
| step [--count N] [--trace | --until-return] | stop-record | registers [read] [NAME...] | registers stop NAME... | memory read --ea A|--real A [--length N] \
| translate EA [--forced] | disassemble [EA] [--count N] | break add --ea A|--real A|--object O [--offset X]|--symbol S [--condition C] [--temporary] [--disabled] \
| break remove|enable|disable ID | break list | registers write NAME=VALUE... | memory write --target T (--bytes HEX|--file F) [--expect HEX|--expect-file F|--expect-sha256 H] \
| patch apply NAME --target T (--bytes HEX|--file F) (--expect-file F|--expect HEX|--expect-sha256 H|--unguarded) [--reapply] | patch undo NAME [--force] | patch list | audit \
| symbols load FILE | symbols unload OBJECT | symbols list | symbols lookup TARGET | symbols rearm | checkpoint save|restore|delete NAME | checkpoint fork NAME [FROM] | checkpoint list \
| screen-trace start [--station P.S] [--rows R..R] [--steps N..M] [--object OBJ] [--command C] | screen-trace stop|status \
| screen-trace history --row R [--station P.S] [--limit N] | screen-trace records [--since ID] [--limit N] | screen-trace get ID \
| watch add --ea A|--real A [--length N] [--access read|write|access] [--condition C] | watch remove ID | watch list | translate detail --ea A \
| object-at EA|--real A | mappings EA|--real A [--length N] | mapping-history [EA] | mapping-history select --ea A|--real A|--object O [--length N] \
| mapping-history unselect ID | provenance track --real A [--length N] | provenance untrack ID | provenance REAL [--length N] | translation-cache \
| trace start --ea A|--real A [--length N] [--kinds map,fetch,exec,load,store,icbi,host] | trace stop | trace status [--take] \
| FAMILY VERB [--KEY VALUE ...] [--args JSON] | raw JSON";

/// Flags that take no value.
const SWITCHES: &[&str] = &["take_over", "wait", "trace", "until_return", "pause", "temporary", "disabled", "forced", "unguarded", "reapply", "force"];
/// Arguments always sent as text, whatever they look like.
const TEXT_KEYS: &[&str] = &["target", "name", "object", "symbol", "text", "source", "from", "condition", "bytes", "expect", "expect_sha256", "client", "station", "rows", "steps", "command"];
/// Arguments that are addresses, offsets or values: sent as text, which the endpoint reads as
/// hex (`0x` optional), whatever digits they have.
const ADDRESS_KEYS: &[&str] = &["ea", "real", "offset", "address", "value", "pc"];
/// Families whose second word is a verb.
const VERBED: &[&str] = &["break", "watch", "symbols", "patch", "checkpoint", "trace", "screen-trace", "memory", "registers"];

/// A word given as an argument's value: a decimal or `0x` number, `true`/`false`, else text.
pub fn value_of(word: &str) -> Value {
    let w = word.trim();
    if let Some(h) = w.strip_prefix("0x").or_else(|| w.strip_prefix("0X")) {
        if !h.is_empty() && h.bytes().all(|b| b.is_ascii_hexdigit() || b == b'_') {
            return Value::String(format!("0x{h}"));
        }
    }
    if !w.is_empty() && w.bytes().all(|b| b.is_ascii_digit()) {
        return match w.parse::<i64>() {
            Ok(n) => Value::Int(n),
            Err(_) => w.parse::<u64>().map_or_else(|_| Value::String(w.to_string()), |n| Value::String(format!("0x{n:x}"))),
        };
    }
    if w.contains('.') {
        if let Ok(f) = w.parse::<f64>() {
            return Value::Float(f);
        }
    }
    match w {
        "true" => Value::Bool(true),
        "false" => Value::Bool(false),
        _ => Value::String(word.to_string()),
    }
}

/// The request the words make: its op and arguments.
pub fn request_of(words: &[String]) -> Result<(String, Object), String> {
    let mut i = 0;
    let first = words.first().ok_or("no request")?.clone();
    if first.starts_with("--") {
        return Err(format!("{first}: the request is named first"));
    }
    i += 1;
    if first == "raw" {
        let [_, text] = words else { return Err("raw JSON: one request object".into()) };
        let Ok(Value::Object(o)) = json::parse(text) else { return Err("raw JSON: one request object".into()) };
        let op = o.get("op").and_then(Value::as_str).ok_or("raw JSON: its op")?.to_string();
        return Ok((op, o));
    }
    let mut op = first.clone();
    let verbs_for = |f: &str| VERBED.contains(&f);
    if let Some(next) = words.get(1).filter(|w| !w.starts_with("--")) {
        let verb_like = next.bytes().all(|b| b.is_ascii_lowercase() || b == b'-');
        if first == "registers" {
            if matches!(next.as_str(), "read" | "write" | "stop") {
                op = format!("registers.{next}");
                i += 1;
            } else {
                op = "registers.read".into();
            }
        } else if verbs_for(&first)
            || matches!((first.as_str(), next.as_str()), ("mapping-history", "select" | "unselect") | ("provenance", "track" | "untrack") | ("translate", "detail"))
            || (verb_like && !matches!(first.as_str(), "translate" | "disassemble" | "object-at" | "provenance" | "mappings" | "mapping-history"))
        {
            op = format!("{first}.{next}");
            i += 1;
        }
    } else if first == "registers" {
        op = "registers.read".into();
    }
    let mut args = Object::new();
    let mut positional = Vec::new();
    while i < words.len() {
        let w = &words[i];
        i += 1;
        let Some(flag) = w.strip_prefix("--") else {
            positional.push(w.clone());
            continue;
        };
        let key = flag.replace('-', "_");
        if key == "no_wait" {
            args.set("wait", false);
            continue;
        }
        if key == "args" {
            let text = words.get(i).ok_or("--args takes a JSON object")?;
            i += 1;
            let Ok(Value::Object(o)) = json::parse(text) else { return Err("--args takes a JSON object".into()) };
            for (k, v) in o.iter() {
                args.set(k, v.clone());
            }
            continue;
        }
        match words.get(i) {
            Some(v) if !SWITCHES.contains(&key.as_str()) && !v.starts_with("--") => {
                let text = TEXT_KEYS.contains(&key.as_str()) || ADDRESS_KEYS.contains(&key.as_str());
                args.set(&key, if text { Value::String(v.clone()) } else { value_of(v) });
                i += 1;
            }
            _ => {
                args.set(&key, true);
            }
        }
    }
    match op.as_str() {
        "registers.read" | "registers.stop" if !positional.is_empty() => {
            args.set("registers", positional.join(" "));
        }
        "break.remove" | "break.enable" | "break.disable" => {
            let [id] = &positional[..] else { return Err(format!("{op} ID")) };
            args.set("breakpoint", id.parse::<i64>().map_err(|_| format!("{op} ID: a breakpoint's number"))?);
        }
        // an id under the op's own field, not "id" (the native server strips a request's "id").
        "watch.remove" | "mapping-history.unselect" | "provenance.untrack" | "screen-trace.get" => {
            let key = match op.as_str() {
                "watch.remove" => "watchpoint",
                "mapping-history.unselect" => "selection",
                "screen-trace.get" => "record",
                _ => "track",
            };
            let [id] = &positional[..] else { return Err(format!("{op} ID")) };
            args.set(key, id.parse::<i64>().map_err(|_| format!("{op} ID: a number"))?);
        }
        "registers.write" => {
            let mut regs = Object::new();
            for p in &positional {
                let (r, v) = p.split_once('=').ok_or_else(|| format!("registers write NAME=VALUE...: {p:?}"))?;
                regs.set(r, v);
            }
            if !regs.is_empty() {
                args.set("registers", regs);
            }
        }
        "patch.apply" | "memory.write" => {
            match &positional[..] {
                [] => {}
                [name] if op == "patch.apply" => {
                    args.set("name", name.as_str());
                }
                _ => return Err(format!("{op}: {}", if op == "patch.apply" { "one NAME" } else { "no words, flags" })),
            }
            files_to_bytes(&mut args, false)?;
        }
        "patch.undo" | "symbols.unload" | "symbols.lookup" | "checkpoint.save" | "checkpoint.restore" | "checkpoint.delete" | "checkpoint.fork" | "symbols.load" if !positional.is_empty() => {
            let key = match op.as_str() {
                "symbols.unload" => "object",
                "symbols.lookup" => "target",
                "symbols.load" => "file",
                _ => "name",
            };
            match &positional[..] {
                [one] => {
                    args.set(key, one.as_str());
                }
                [one, from] if op == "checkpoint.fork" => {
                    args.set(key, one.as_str());
                    args.set("from", from.as_str());
                }
                _ => return Err(format!("{op}: one {}", key.to_uppercase())),
            }
            if op == "symbols.load" {
                files_to_bytes(&mut args, true)?;
            }
        }
        "symbols.load" => files_to_bytes(&mut args, true)?,
        "translate" | "disassemble" | "object-at" | "provenance" | "mappings" | "mapping-history" if !positional.is_empty() => {
            let [ea] = &positional[..] else { return Err(format!("{op} takes one address")) };
            args.set("ea", ea.as_str());
        }
        _ if !positional.is_empty() => {
            args.set("args", Value::Array(positional.iter().map(|w| value_of(w)).collect()));
        }
        _ => {}
    }
    Ok((op, args))
}

/// The client's side of a request that names files: `--file` (a write's or a patch's new
/// bytes, sent as hex; for `symbols.load`, the manifest, sent as its text) and `--expect-file`
/// (the bytes a guard expects, as hex), read here; `source` names them.
fn files_to_bytes(args: &mut Object, manifest: bool) -> Result<(), String> {
    let path = |args: &Object, k: &str| match args.get(k) {
        None => Ok(None),
        Some(Value::String(p)) => Ok(Some(p.clone())),
        Some(_) => Err(format!("--{}: a file's path", k.replace('_', "-"))),
    };
    let (file, expect) = (path(args, "file")?, path(args, "expect_file")?);
    let read = |p: &str| std::fs::read(p).map_err(|e| format!("{p}: {e}"));
    if let Some(f) = &file {
        let data = read(f)?;
        if manifest {
            args.set("text", String::from_utf8(data).map_err(|_| format!("{f}: not UTF-8 text"))?);
        } else {
            args.set("bytes", super::args::hex_bytes(&data));
        }
    }
    if let Some(e) = &expect {
        args.set("expect", super::args::hex_bytes(&read(e)?));
    }
    if args.get("source").is_none() {
        let source = match (&file, &expect) {
            (Some(f), Some(e)) => Some(format!("{f} over {e}")),
            (Some(f), None) => Some(f.clone()),
            _ => None,
        };
        if let Some(src) = source {
            args.set("source", src);
        }
    }
    let mut kept = Object::new();
    for (k, v) in args.iter().filter(|(k, _)| !matches!(*k, "file" | "expect_file")) {
        kept.set(k, v.clone());
    }
    *args = kept;
    Ok(())
}

/// Send one request to the machine running in `machine`: the answer (its `ok` false when
/// refused), or why the endpoint could not be asked.
pub fn ask(machine: &Path, op: &str, args: &Object) -> Result<Object, String> {
    let addr = discovery::endpoint_of(machine, Endpoint::Api)?;
    let token = discovery::token_of(machine)?;
    let stream = solstice_host::net::connect(&addr, Duration::from_secs(5)).map_err(|e| format!("{addr}: {e}"))?;
    let mut reader = BufReader::new(stream.duplicate().map_err(|e| e.to_string())?);
    let mut line = String::new();
    reader.read_line(&mut line).map_err(|e| format!("{addr}: {e}"))?;
    let hello = json::parse(&line).map_err(|_| format!("{addr}: not a debug endpoint"))?;
    if hello.get("hello").and_then(Value::as_str) != Some("solstice-debug") || hello.get("protocol").and_then(Value::as_i64) != Some(1) {
        return Err(format!("{addr}: not a solstice-debug endpoint of protocol 1"));
    }
    let mut req = Object::new().with("id", 1u64).with("op", op).with("token", token);
    for (k, v) in args.iter() {
        if !matches!(k, "id" | "op" | "token") {
            req.set(k, v.clone());
        }
    }
    let mut out = &stream;
    out.write_all(format!("{}\n", Value::Object(req).dump()).as_bytes()).map_err(|e| e.to_string())?;
    loop {
        line.clear();
        if reader.read_line(&mut line).map_err(|e| e.to_string())? == 0 {
            return Err(format!("{addr}: the endpoint closed without an answer"));
        }
        if let Ok(Value::Object(o)) = json::parse(&line) {
            if o.get("ok").is_some() && matches!(o.get("id"), Some(Value::Int(1)) | Some(Value::Null)) {
                return Ok(o);
            }
        }
    }
}

/// `solstice debug ...`: `args` after the command's name.  The exit status.
pub fn main(prog: &str, args: &[String]) -> i32 {
    let usage = |why: &str| {
        eprintln!("{prog}: {why}\nusage: {prog} {USAGE}");
        2
    };
    let json_out = args.iter().any(|a| a == "--json");
    let words: Vec<String> = args.iter().filter(|a| *a != "--json").cloned().collect();
    let Some((dir, rest)) = words.split_first() else { return usage("debug DIR: the machine's directory") };
    if dir.starts_with("--") {
        return usage(&format!("{dir}: the machine is named first: {prog} debug DIR ..."));
    }
    let (op, a) = match request_of(rest) {
        Ok(x) => x,
        Err(why) => return usage(&why),
    };
    match ask(Path::new(dir), &op, &a) {
        Ok(answer) => {
            let ok = answer.get("ok").and_then(Value::as_bool) == Some(true);
            if json_out {
                println!("{}", Value::Object(answer).dump());
            } else if ok {
                println!("{}", human(&answer));
            } else {
                let f = |k| answer.get(k).and_then(Value::as_str).unwrap_or("").to_string();
                eprintln!("{prog} debug: {op}: {}: {}", f("error"), f("message"));
            }
            i32::from(!ok)
        }
        Err(why) => {
            if json_out {
                let o = Object::new().with("id", Value::Null).with("ok", false).with("error", "no-endpoint").with("message", why.as_str());
                println!("{}", Value::Object(o).dump());
            }
            eprintln!("{prog} debug: {why}");
            1
        }
    }
}

fn s<'a>(o: &'a Value, k: &str) -> &'a str {
    o.get(k).and_then(Value::as_str).unwrap_or("-")
}

/// A stop record as one line.
pub fn stop_line(r: &Value) -> String {
    let reason = match (s(r, "reason"), r.get("breakpoint").and_then(Value::as_i64)) {
        ("breakpoint", Some(n)) => format!("breakpoint #{n}"),
        (x, _) => x.to_string(),
    };
    let why = r.get("why").and_then(Value::as_str).map_or(String::new(), |w| format!(" ({w})"));
    let step = r.get("step").map_or("-".into(), |v| v.dump());
    let mut line = format!("{reason}{why} at {} (real {}) step {step}: {}  {}", s(r, "pc"), s(r, "real"), s(r, "instruction"), s(r, "disassembly"));
    if let (Some(o), Some(off)) = (r.get("object").and_then(Value::as_str), r.get("offset").and_then(Value::as_str)) {
        line.push_str(&format!("  [{o}+{off}]"));
    }
    if let Some(Value::Object(regs)) = r.get("registers") {
        let list: Vec<String> = regs.iter().map(|(k, v)| format!("{k}={}", v.as_str().unwrap_or(""))).collect();
        if !list.is_empty() {
            line.push_str(&format!("\n  {}", list.join(" ")));
        }
    }
    line
}

/// An answer as text for a person.
pub fn human(a: &Object) -> String {
    let get = |k: &str| a.get(k);
    let mut out = Vec::new();
    if let Some(Value::Array(trace)) = get("trace") {
        out.extend(trace.iter().map(|r| format!("  {}", stop_line(r).replace('\n', "\n    "))));
    }
    if let Some(Some(st)) = get("status").map(Value::as_object) {
        let st = Value::Object(st.clone());
        let reason = st.get("reason").and_then(Value::as_str).map_or(String::new(), |r| format!(" ({r})"));
        out.push(format!(
            "{}{reason} at {} step {}, client {}, access {}",
            s(&st, "state"),
            s(&st, "pc"),
            st.get("step").map_or("-".into(), |v| v.dump()),
            s(&st, "client"),
            s(&st, "access")
        ));
    }
    if let Some(Value::Object(regs)) = get("registers") {
        out.extend(regs.iter().map(|(k, v)| format!("{k:<6} {:>16}", v.as_str().unwrap_or(""))));
    }
    if let Some(Value::String(bytes)) = get("bytes") {
        let base = get("address").and_then(Value::as_str).and_then(|h| u64::from_str_radix(h, 16).ok()).unwrap_or(0);
        for (n, chunk) in bytes.as_bytes().chunks(32).enumerate() {
            let text = std::str::from_utf8(chunk).unwrap_or("");
            let grouped: Vec<&str> = (0..text.len()).step_by(8).map(|i| &text[i..(i + 8).min(text.len())]).collect();
            out.push(format!("{:016x}  {}", base + 16 * n as u64, grouped.join(" ")));
        }
    }
    if let Some(Value::Array(list)) = get("instructions") {
        out.extend(list.iter().map(|i| format!("{:>16}  {}  {}", s(i, "ea"), s(i, "word"), s(i, "disassembly"))));
    }
    if let Some(i @ Value::Object(_)) = get("instruction") {
        out.push(format!("{:>16}  {}  {}", s(i, "ea"), s(i, "word"), s(i, "disassembly")));
    }
    let bp = |b: &Value| {
        let pending = b.get("pending").and_then(Value::as_str).map_or(String::new(), |p| format!(" pending: {p}"));
        let on = if b.get("enabled").and_then(Value::as_bool) == Some(true) { "enabled" } else { "disabled" };
        format!("#{} {} {on} hits {} stops {}{pending}", b.get("id").map_or("-".into(), |v| v.dump()), s(b, "target"), b.get("hits").map_or("-".into(), |v| v.dump()), b.get("stops").map_or("-".into(), |v| v.dump()))
    };
    if let Some(b @ Value::Object(_)) = get("breakpoint") {
        out.push(bp(b));
    }
    if let Some(Value::Array(list)) = get("breakpoints") {
        out.extend(list.iter().map(bp));
        if list.is_empty() {
            out.push("no breakpoints".into());
        }
    }
    if get("forced").is_some() && get("ea").is_some() {
        out.push(match get("real").and_then(Value::as_str) {
            Some(r) => format!("ea {} -> real {r}", s(&Value::Object(a.clone()), "ea")),
            None => format!("ea {} does not translate", s(&Value::Object(a.clone()), "ea")),
        });
    }
    if get("taken_over").is_some() {
        out.push("control taken over from another connection".into());
    }
    if get("attached").is_some() {
        out.push(format!(
            "attached as {}; the machine is {}{}",
            s(&Value::Object(a.clone()), "client"),
            s(&Value::Object(a.clone()), "state"),
            if get("pause_pending").is_some() { "; the pause is pending: the next IPL waits at its first instruction" } else { "" }
        ));
    }
    if get("detached").is_some() {
        out.push(format!("detached; the machine is {}", s(&Value::Object(a.clone()), "state")));
    }
    if let Some(r @ Value::Object(_)) = get("stop") {
        out.push(stop_line(r));
    }
    if let Some(Value::Object(u)) = get("until_return") {
        let u = Value::Object(u.clone());
        let returned = u.get("returned").and_then(Value::as_bool) == Some(true);
        out.push(if returned { format!("returned to {}", s(&u, "to")) } else { format!("not returned to {}", s(&u, "to")) });
    }
    if out.is_empty() {
        if let Some(Value::String(state)) = get("state") {
            out.push(format!("the machine is {state}"));
        }
    }
    if out.is_empty() {
        let mut rest = Object::new();
        for (k, v) in a.iter().filter(|(k, _)| !matches!(*k, "id" | "ok")) {
            rest.set(k, v.clone());
        }
        out.push(if rest.is_empty() { "ok".into() } else { Value::Object(rest).dump_pretty(2) });
    }
    out.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(s: &str) -> Vec<String> {
        s.split_whitespace().map(str::to_string).collect()
    }

    #[test]
    fn the_words_make_the_request() {
        let r = |s: &str| {
            let (op, a) = request_of(&words(s)).unwrap();
            (op, Value::Object(a).dump())
        };
        assert_eq!(r("break add --object OBJA --offset 0x40"), ("break.add".into(), r#"{"object": "OBJA", "offset": "0x40"}"#.into()));
        assert_eq!(r("continue --wait"), ("continue".into(), r#"{"wait": true}"#.into()));
        assert_eq!(r("registers pc lr r3"), ("registers.read".into(), r#"{"registers": "pc lr r3"}"#.into()));
        assert_eq!(r("registers"), ("registers.read".into(), "{}".into()));
        assert_eq!(r("registers stop pc r3"), ("registers.stop".into(), r#"{"registers": "pc r3"}"#.into()));
        assert_eq!(r("memory read --ea 0x8000000000400100 --length 64"), ("memory.read".into(), r#"{"ea": "0x8000000000400100", "length": 64}"#.into()));
        assert_eq!(r("step --count 30 --trace"), ("step".into(), r#"{"count": 30, "trace": true}"#.into()));
        assert_eq!(r("step --trace --count 3"), ("step".into(), r#"{"trace": true, "count": 3}"#.into()));
        assert_eq!(r("step --until-return --timeout 2.5"), ("step".into(), r#"{"until_return": true, "timeout": 2.5}"#.into()));
        assert_eq!(r("break remove 3"), ("break.remove".into(), r#"{"breakpoint": 3}"#.into()));
        // the id goes in the op's own field (the native server strips a request's "id").
        assert_eq!(r("watch remove 3"), ("watch.remove".into(), r#"{"watchpoint": 3}"#.into()));
        assert_eq!(r("mapping-history unselect 2"), ("mapping-history.unselect".into(), r#"{"selection": 2}"#.into()));
        assert_eq!(r("provenance untrack 4"), ("provenance.untrack".into(), r#"{"track": 4}"#.into()));
        assert_eq!(r("screen-trace get 5"), ("screen-trace.get".into(), r#"{"record": 5}"#.into()));
        assert_eq!(r("translate 0x1004 --forced"), ("translate".into(), r#"{"forced": true, "ea": "0x1004"}"#.into()));
        assert_eq!(r("object-at 0x1004"), ("object-at".into(), r#"{"ea": "0x1004"}"#.into()));
        assert_eq!(r("pause --no-wait"), ("pause".into(), r#"{"wait": false}"#.into()));
        assert_eq!(r("checkpoint save before-call"), ("checkpoint.save".into(), r#"{"name": "before-call"}"#.into()));
        assert_eq!(r("checkpoint fork b a"), ("checkpoint.fork".into(), r#"{"name": "b", "from": "a"}"#.into()));
        assert_eq!(r("checkpoint list"), ("checkpoint.list".into(), "{}".into()));
        assert_eq!(r("registers write r3=0x10 r4=5"), ("registers.write".into(), r#"{"registers": {"r3": "0x10", "r4": "5"}}"#.into()));
        // an address is hex as the records write it, a count decimal (numbers.rs)
        assert_eq!(r("memory read --ea 1000 --length 16"), ("memory.read".into(), r#"{"ea": "1000", "length": 16}"#.into()));
        assert_eq!(r("break add --object OBJA --offset 934"), ("break.add".into(), r#"{"object": "OBJA", "offset": "934"}"#.into()));
        assert_eq!(r("translate 1004"), ("translate".into(), r#"{"ea": "1004"}"#.into()));
        assert_eq!(r("memory write --target 4096 --bytes 0011 --expect 2233"), ("memory.write".into(), r#"{"target": "4096", "bytes": "0011", "expect": "2233"}"#.into()));
        assert_eq!(r("patch undo p1 --force"), ("patch.undo".into(), r#"{"force": true, "name": "p1"}"#.into()));
        assert_eq!(r("symbols lookup OBJA+0x10"), ("symbols.lookup".into(), r#"{"target": "OBJA+0x10"}"#.into()));
        assert_eq!(r("audit"), ("audit".into(), "{}".into()));
        assert_eq!(r("break add --target object:OBJA+0x40 --condition r3"), ("break.add".into(), r#"{"target": "object:OBJA+0x40", "condition": "r3"}"#.into()));
        // files are read by the client
        let dir = std::env::temp_dir().join(format!("solstice-debug-cli-files-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (new, old, manifest) = (dir.join("new.bin"), dir.join("old.bin"), dir.join("m.txt"));
        std::fs::write(&new, [0x60, 0, 0, 0]).unwrap();
        std::fs::write(&old, [0x48, 0, 0, 1]).unwrap();
        std::fs::write(&manifest, "object OBJA\n").unwrap();
        let (n, o, m) = (new.display().to_string(), old.display().to_string(), manifest.display().to_string());
        let (op, a) = request_of(&words(&format!("patch apply p1 --target ea:0x1000 --file {n} --expect-file {o} --reapply"))).unwrap();
        // a name is written as JSON writes a string (a Windows name's backslashes escaped)
        let source = Value::String(format!("{n} over {o}")).dump();
        assert_eq!((op.as_str(), Value::Object(a).dump()), ("patch.apply", format!(r#"{{"target": "ea:0x1000", "reapply": true, "name": "p1", "bytes": "60000000", "expect": "48000001", "source": {source}}}"#)));
        let (op, a) = request_of(&words(&format!("symbols load {m}"))).unwrap();
        let source = Value::String(m.clone()).dump();
        assert_eq!((op.as_str(), Value::Object(a).dump()), ("symbols.load", format!(r#"{{"text": "object OBJA\n", "source": {source}}}"#)));
        assert!(request_of(&words("patch apply p1 --file /nonexistent/x")).is_err());
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(r("screen-trace start"), ("screen-trace.start".into(), "{}".into()));
        assert_eq!(r("screen-trace start --station 0.0 --rows 9"), ("screen-trace.start".into(), r#"{"station": "0.0", "rows": "9"}"#.into()));
        assert_eq!(r("screen-trace history --row 9 --station 1.0"), ("screen-trace.history".into(), r#"{"row": 9, "station": "1.0"}"#.into()));
        assert_eq!(r("watch add --ea 0x2000 --length 4 --access write"), ("watch.add".into(), r#"{"ea": "0x2000", "length": 4, "access": "write"}"#.into()));
        assert_eq!(r("mapping-history select --ea 0x1000"), ("mapping-history.select".into(), r#"{"ea": "0x1000"}"#.into()));
        assert_eq!(r("provenance track --real 0x2000 --length 8"), ("provenance.track".into(), r#"{"real": "0x2000", "length": 8}"#.into()));
        assert_eq!(r("translate detail --ea 0x1000"), ("translate.detail".into(), r#"{"ea": "0x1000"}"#.into()));
        assert_eq!(r("provenance 0x2000"), ("provenance".into(), r#"{"ea": "0x2000"}"#.into()));
        assert_eq!(r("patch apply --args {\"x\":1}"), ("patch.apply".into(), r#"{"x": 1}"#.into()));
        assert_eq!(r("raw {\"op\":\"status\"}").0, "status");
        assert_eq!(r("detach"), ("detach".into(), "{}".into()));
        assert_eq!(r("attach --take-over"), ("attach".into(), r#"{"take_over": true}"#.into()));
        for bad in ["--json", "break remove", "break remove x", "raw nope", "translate 1 2"] {
            assert!(request_of(&words(bad)).is_err(), "{bad}");
        }
        assert_eq!(value_of("18446744073709551615"), Value::String("0xffffffffffffffff".into()));
    }

    #[test]
    fn answers_read_as_text() {
        let a = |t: &str| match json::parse(t).unwrap() {
            Value::Object(o) => human(&o),
            _ => unreachable!(),
        };
        let stop = r#"{"id": 1, "ok": true, "stop": {"reason": "breakpoint", "breakpoint": 7, "step": 12, "pc": "1008", "real": "00001008", "instruction": "7ca32214", "disassembly": "add r5, r3, r4", "registers": {"r3": "5"}}}"#;
        assert_eq!(a(stop), "breakpoint #7 at 1008 (real 00001008) step 12: 7ca32214  add r5, r3, r4\n  r3=5");
        assert_eq!(a(r#"{"id": 1, "ok": true, "registers": {"pc": "1000"}}"#), "pc                 1000");
        assert_eq!(a(r#"{"id": 1, "ok": true, "space": "real", "address": "2000", "length": 4, "bytes": "00000bc3"}"#), "0000000000002000  00000bc3");
        assert_eq!(a(r#"{"id": 1, "ok": true, "ea": "1004", "forced": false, "real": "1004"}"#), "ea 1004 -> real 1004");
        assert_eq!(a(r#"{"id": 1, "ok": true}"#), "ok");
        assert_eq!(a(r#"{"id": 1, "ok": true, "state": "running"}"#), "the machine is running");
    }
}
