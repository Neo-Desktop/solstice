//! GDB's monitor commands of the screen family: `screen-trace on|off|status|show` and the
//! display part of `provenance` (`provenance display ROW [STATION]`), each the family's command,
//! its answer printed.

use solstice_formats::json::Value;

use super::conn::Conn;
use crate::debug::families::screen::{parse_station, Command as Screen, Filter};
use crate::debug::families::FamilyCommand;
use crate::debug::{Command, Reply};

fn screen(c: Screen) -> Command {
    Command::Family(FamilyCommand::Screen(c))
}

/// Characters of an operation's JSON a history line shows (`screen-trace show ID` has it all).
const OP_SHOWN: usize = 160;

const USAGE: &str = "usage: monitor screen-trace on [station=P.S,.. rows=R|R..R steps=N..M object=OBJ command=wtd,clear,..] | off | status | show ID | history ROW [STATION]";

/// The `provenance` words this family answers: `display`, `screen` or `row`.
pub(super) fn is_display(args: &[&str]) -> bool {
    matches!(args.first(), Some(&("display" | "screen" | "row")))
}

impl Conn {
    /// `screen-trace ...`.
    pub(super) fn screen_monitor(&self, args: &[&str]) -> String {
        let (cmd, what) = match args {
            ["on", filter @ ..] => match Filter::parse_words(filter) {
                Ok(f) => (Screen::Start(f), "screen-trace on"),
                Err(e) => return format!("screen-trace: {e}"),
            },
            ["off"] => (Screen::Stop, "screen-trace off"),
            ["status"] | [] => (Screen::Status, "screen-trace"),
            ["show", id] => match id.trim_start_matches('#').parse() {
                Ok(id) => (Screen::Get(id), "record"),
                Err(_) => return USAGE.to_string(),
            },
            ["history", rest @ ..] => return self.display_provenance(rest),
            _ => return USAGE.to_string(),
        };
        match self.command(screen(cmd)) {
            Ok(Reply::Value(v)) if what == "record" => v.dump_pretty(2),
            Ok(Reply::Value(v)) => format!("{what}: {}", status_line(&v)),
            Ok(other) => format!("{other:?}"),
            Err(e) => format!("screen-trace: {e}"),
        }
    }

    /// `provenance display ROW [STATION]`: the traced writes that addressed or changed a screen
    /// row, oldest first: where each came from and whether a later write replaced it.
    pub(super) fn display_provenance(&self, args: &[&str]) -> String {
        let args = if is_display(args) { &args[1..] } else { args };
        let usage = "usage: monitor provenance display ROW [STATION]  (STATION P.S, default every station)".to_string();
        let (row, station) = match args {
            [row] => (row.parse::<u8>().ok(), Ok(None)),
            [row, st] => (row.parse::<u8>().ok(), parse_station(st).map(Some)),
            _ => return usage,
        };
        let (Some(row), Ok(station)) = (row.filter(|r| *r >= 1), station) else { return usage };
        match self.command(screen(Screen::History { station, row, limit: 32 })) {
            Ok(Reply::Value(v)) => history_text(&v),
            Ok(other) => format!("{other:?}"),
            Err(e) => format!("provenance: {e}"),
        }
    }
}

fn status_line(v: &Value) -> String {
    let get = |k: &str| v.get(k).map(|x| x.dump()).unwrap_or_else(|| "null".into());
    format!(
        "{} (writes {}, recorded {}, replaced {}, kept {}; filter {}; file {})",
        if v.get("on").and_then(Value::as_bool) == Some(true) { "on" } else { "off" },
        get("writes"),
        get("recorded"),
        get("replaced"),
        get("kept"),
        get("filter"),
        get("file")
    )
}

/// A row's history as lines.
fn history_text(v: &Value) -> String {
    let s = |x: Option<&Value>| x.and_then(Value::as_str).unwrap_or("").to_string();
    let mut out = format!("row {} of station {}: now {:?}\n", v.get("row").map(|x| x.dump()).unwrap_or_default(), s(v.get("station")), s(v.get("now")));
    let writes = v.get("writes").and_then(Value::as_array).unwrap_or(&[]);
    if writes.is_empty() {
        out.push_str("  no traced write addressed or changed it (is the trace on, and does its filter select it?)\n");
    }
    for w in writes {
        let sub = w.get("submit");
        let at = match (sub.and_then(|x| x.get("object")).and_then(Value::as_str), sub.and_then(|x| x.get("offset")).and_then(Value::as_str)) {
            (Some(o), Some(off)) => format!(" ({o}+{off})"),
            _ => String::new(),
        };
        out.push_str(&format!(
            "  #{} step {} station {}: pc {}{at}, source real {}\n",
            w.get("id").map(|x| x.dump()).unwrap_or_default(),
            w.get("step").map(|x| x.dump()).unwrap_or_default(),
            s(w.get("station")),
            s(sub.and_then(|x| x.get("pc"))),
            s(w.get("source_real"))
        ));
        if w.get("changed").and_then(Value::as_bool) == Some(true) {
            out.push_str(&format!("      before {:?}\n      after  {:?}\n", s(w.get("before")), s(w.get("after"))));
        } else {
            out.push_str("      the row did not change\n");
        }
        for op in w.get("ops").and_then(Value::as_array).unwrap_or(&[]) {
            let text = op.dump();
            let shown: String = text.chars().take(OP_SHOWN).collect();
            out.push_str(&format!("      {shown}{}\n", if shown.len() < text.len() { " ..." } else { "" }));
        }
        if let Some(r) = w.get("rejected").and_then(Value::as_str) {
            out.push_str(&format!("      REJECTED by the display, sense {r}\n"));
        }
        if let Some(r) = w.get("replaced").filter(|r| !matches!(r, Value::Null)) {
            out.push_str(&format!(
                "      replaced at step {} ({}{})\n",
                r.get("step").map(|x| x.dump()).unwrap_or_default(),
                s(r.get("how")),
                r.get("by").and_then(Value::as_i64).map(|b| format!(" by #{b}")).unwrap_or_default()
            ));
        }
    }
    out.trim_end().to_string()
}
