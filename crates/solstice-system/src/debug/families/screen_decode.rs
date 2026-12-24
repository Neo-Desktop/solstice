//! A 5250 datastream as operations: each command and each order of a Write To Display, with the
//! buffer address (row, column) it acts at, decoded the way the machine's display decodes them
//! (`solstice_devices::display5250`), so what the trace says a write did is what the display
//! did with it.  Read-only: nothing here paints a screen.

pub use solstice_devices::datastream::command_name;
use solstice_devices::datastream::WITH_CONTROL;
use solstice_devices::display::is_nondisplay as nondisplay;
use solstice_devices::display5250::cp037_char;
use solstice_formats::json::{Object, Value};

/// The command a filter names: a byte (`11`, `0x11`) or a name (`wtd`, `clear-unit`, `restore`,
/// `save`, `wsf`, `read-mdt`, ...).
pub fn parse_command(text: &str) -> Option<u8> {
    let t = text.trim().to_ascii_lowercase();
    let named = match t.as_str() {
        "wtd" | "write-to-display" => Some(0x11),
        "clear" | "clear-unit" => Some(0x40),
        "clear-alternate" | "clear-unit-alternate" => Some(0x20),
        "clear-format-table" => Some(0x50),
        "save" | "save-screen" => Some(0x02),
        "restore" | "restore-screen" => Some(0x12),
        "wsf" | "write-structured-field" => Some(0xf3),
        "error" | "write-error-code" => Some(0x21),
        "roll" => Some(0x53),
        "read-mdt" => Some(0x52),
        "read-input" => Some(0x42),
        "read-screen" => Some(0x62),
        "read-immediate" => Some(0x72),
        _ => None,
    };
    named.or_else(|| u8::from_str_radix(t.trim_start_matches("0x"), 16).ok())
}

/// What one operation is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OpKind {
    /// `04 cc`: a command, its control bytes (a structured field's whole length-prefixed body).
    Command { code: u8, control: Vec<u8> },
    /// Bytes after a command other than Write To Display: the display skips them.
    Skipped(Vec<u8>),
    /// `01`: start of header, its bytes.
    Header(Vec<u8>),
    /// `11 rr cc`: set buffer address.
    SetAddress,
    /// `13 rr cc`: insert cursor.
    InsertCursor { row: u8, col: u8 },
    /// `02 rr cc ch`: repeat `byte` through (row, col).
    Repeat { row: u8, col: u8, byte: u8 },
    /// `12 rr cc` and its attribute-type bytes: erased through (row, col).
    Erase { row: u8, col: u8, types: Vec<u8> },
    /// `1d`: start of field -- the attribute cell at the op's address, then its initial data.
    Field { ffw: u16, fcws: Vec<u16>, attr: u8, len: u16, data: Vec<u8> },
    /// `10 ll ll`: transparent data, painted verbatim.
    Transparent(Vec<u8>),
    /// A display attribute (`20`..`3f`): one cell.
    Attribute(u8),
    /// A run of data bytes (`40`..`ff`, and nulls): one cell each.
    Text(Vec<u8>),
    /// An order the display does not decode (it counts it and goes on); `03`, which it skips.
    Unknown(u8),
    /// The datastream ended inside an order or a command.
    Truncated(u8),
}

/// One operation: what it is, where in the datastream it starts, and the buffer address
/// (1-based row and column) it acts at -- `None` before any Clear Unit or Set Buffer Address
/// (the display's address then is whatever its last write left).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Op {
    pub kind: OpKind,
    pub offset: usize,
    pub row: Option<u8>,
    pub col: Option<u8>,
    /// Cells it paints, from its address.
    pub cells: usize,
}

/// A run of EBCDIC bytes as the display paints them.
pub fn text_of(bytes: &[u8]) -> String {
    bytes.iter().map(|&b| cp037_char(b)).collect()
}

/// Bytes as lowercase hex.
pub fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

impl Op {
    /// The rows (1-based) the op paints or addresses, on a screen `cols` wide.
    pub fn rows(&self, cols: usize) -> Vec<u8> {
        let Some(row) = self.row else { return Vec::new() };
        let col = self.col.unwrap_or(1) as usize;
        let start = (row as usize - 1) * cols + (col - 1);
        let last = start + self.cells.max(1) - 1;
        ((start / cols + 1)..=(last / cols + 1)).map(|r| r as u8).collect()
    }

    pub fn name(&self) -> &'static str {
        match self.kind {
            OpKind::Command { .. } => "command",
            OpKind::Skipped(_) => "skipped",
            OpKind::Header(_) => "header",
            OpKind::SetAddress => "set-address",
            OpKind::InsertCursor { .. } => "insert-cursor",
            OpKind::Repeat { .. } => "repeat",
            OpKind::Erase { .. } => "erase",
            OpKind::Field { .. } => "field",
            OpKind::Transparent(_) => "transparent",
            OpKind::Attribute(_) => "attribute",
            OpKind::Text(_) => "text",
            OpKind::Unknown(_) => "unknown",
            OpKind::Truncated(_) => "truncated",
        }
    }

    pub fn to_json(&self) -> Object {
        let mut o = Object::new();
        o.set("op", self.name());
        o.set("offset", self.offset as u64);
        o.set("row", self.row.map(u64::from));
        o.set("col", self.col.map(u64::from));
        if self.cells > 0 {
            o.set("cells", self.cells as u64);
        }
        match &self.kind {
            OpKind::Command { code, control } => {
                o.set("code", format!("{code:02x}"));
                o.set("name", command_name(*code));
                o.set("control", hex(control));
            }
            OpKind::Skipped(b) | OpKind::Header(b) | OpKind::Transparent(b) => {
                o.set("bytes", hex(b));
            }
            OpKind::SetAddress => {}
            OpKind::InsertCursor { row, col } => {
                o.set("to", Value::from(vec![u64::from(*row), u64::from(*col)]));
            }
            OpKind::Repeat { row, col, byte } => {
                o.set("to", Value::from(vec![u64::from(*row), u64::from(*col)]));
                o.set("byte", format!("{byte:02x}"));
            }
            OpKind::Erase { row, col, types } => {
                o.set("to", Value::from(vec![u64::from(*row), u64::from(*col)]));
                o.set("types", hex(types));
            }
            OpKind::Field { ffw, fcws, attr, len, data } => {
                o.set("ffw", format!("{ffw:04x}"));
                o.set("fcws", Value::from(fcws.iter().map(|f| format!("{f:04x}")).collect::<Vec<_>>()));
                o.set("attr", format!("{attr:02x}"));
                o.set("len", u64::from(*len));
                if nondisplay(*attr) {
                    o.set("nondisplay", true);
                    o.set("text", "*".repeat(data.len()));
                } else {
                    o.set("text", text_of(data));
                    o.set("bytes", hex(data));
                }
            }
            OpKind::Attribute(a) => {
                o.set("attr", format!("{a:02x}"));
            }
            OpKind::Text(b) => {
                o.set("text", text_of(b));
                o.set("bytes", hex(b));
            }
            OpKind::Unknown(b) | OpKind::Truncated(b) => {
                o.set("byte", format!("{b:02x}"));
            }
        }
        o
    }
}

/// The decode of one datastream on a screen of `size` (rows, columns); `alternate` is the
/// station's alternate presentation space, which a Clear Unit Alternate selects.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Decoded {
    pub ops: Vec<Op>,
    /// The screen's columns after the datastream (a Clear Unit Alternate changes them).
    pub cols: usize,
}

impl Decoded {
    /// The command codes the datastream carries, in order.
    pub fn commands(&self) -> Vec<u8> {
        self.ops
            .iter()
            .filter_map(|o| match o.kind {
                OpKind::Command { code, .. } => Some(code),
                _ => None,
            })
            .collect()
    }

    /// The rows the datastream's orders address or paint.
    pub fn rows(&self) -> Vec<u8> {
        let mut rows: Vec<u8> = self.ops.iter().flat_map(|o| o.rows(self.cols)).collect();
        rows.sort_unstable();
        rows.dedup();
        rows
    }

    /// The text runs it paints: (row, column, text) of each run with an address.
    pub fn texts(&self) -> Vec<(u8, u8, String)> {
        self.ops
            .iter()
            .filter_map(|o| {
                let bytes = match &o.kind {
                    OpKind::Text(b) | OpKind::Transparent(b) => b,
                    OpKind::Field { data, attr, .. } if !nondisplay(*attr) => data,
                    _ => return None,
                };
                let (row, col) = (o.row?, o.col?);
                // a field's data starts after its attribute cell
                let (row, col) = if matches!(o.kind, OpKind::Field { .. }) { advance(row, col, 1, self.cols) } else { (row, col) };
                let text = text_of(bytes);
                (!text.trim().is_empty()).then_some((row, col, text))
            })
            .collect()
    }
}

/// (row, col) moved on `n` cells on a screen `cols` wide.
pub fn advance(row: u8, col: u8, n: usize, cols: usize) -> (u8, u8) {
    let at = (row as usize - 1) * cols + (col as usize - 1) + n;
    ((at / cols + 1) as u8, (at % cols + 1) as u8)
}

/// Decode `b` on a screen of `size`, `alternate` the station's alternate space.
pub fn decode(b: &[u8], size: (usize, usize), alternate: Option<(usize, usize)>) -> Decoded {
    let (mut rows, mut cols) = size;
    let mut pos: Option<usize> = None;
    let mut ops = Vec::new();
    let n = b.len();
    let mut i = 0;
    let mut in_wtd = false;
    let place = |pos: Option<usize>, cols: usize| match pos {
        Some(p) => (Some((p / cols + 1) as u8), Some((p % cols + 1) as u8)),
        None => (None, None),
    };
    let push = |ops: &mut Vec<Op>, kind: OpKind, offset: usize, at: Option<usize>, cells: usize, cols: usize| {
        let (row, col) = place(at, cols);
        ops.push(Op { kind, offset, row, col, cells });
    };
    while i < n {
        let x = b[i];
        let start = i;
        if x == 0x04 {
            let Some(&cmd) = b.get(i + 1) else {
                push(&mut ops, OpKind::Truncated(x), start, None, 0, cols);
                break;
            };
            i += 2;
            let mut control = Vec::new();
            if WITH_CONTROL.contains(&cmd) {
                let end = (i + 2).min(n);
                control.extend_from_slice(&b[i..end]);
                i = end;
            }
            if cmd == 0x20 && i < n {
                control.push(b[i]);
                i += 1;
            }
            if cmd == 0xf3 || cmd == 0x70 {
                let ll = match (b.get(i), b.get(i + 1)) {
                    (Some(&hi), Some(&lo)) => ((hi as usize) << 8) | lo as usize,
                    _ => 0,
                };
                let end = (i + ll.max(2)).min(n);
                control.extend_from_slice(&b[i..end]);
                i = end;
            }
            match cmd {
                0x40 => {
                    (rows, cols) = (24, 80);
                    pos = Some(0);
                }
                0x20 => {
                    if let Some(alt) = alternate {
                        (rows, cols) = alt;
                        pos = Some(0);
                    }
                }
                _ => {}
            }
            push(&mut ops, OpKind::Command { code: cmd, control }, start, None, 0, cols);
            in_wtd = cmd == 0x11;
            continue;
        }
        if !in_wtd {
            let end = b[i..].iter().position(|&c| c == 0x04).map_or(n, |p| i + p);
            push(&mut ops, OpKind::Skipped(b[i..end].to_vec()), start, None, 0, cols);
            i = end;
            continue;
        }
        let cells_total = rows * cols;
        let target = |r: u8, c: u8| (r.saturating_sub(1) as usize) * cols + c.saturating_sub(1) as usize;
        match x {
            0x01 => {
                let Some(&len) = b.get(i + 1) else {
                    push(&mut ops, OpKind::Truncated(x), start, pos, 0, cols);
                    break;
                };
                let end = (i + 2 + len as usize).min(n);
                push(&mut ops, OpKind::Header(b[i + 2..end].to_vec()), start, pos, 0, cols);
                i = end;
            }
            0x11 | 0x13 => {
                let (Some(&r), Some(&c)) = (b.get(i + 1), b.get(i + 2)) else {
                    push(&mut ops, OpKind::Truncated(x), start, pos, 0, cols);
                    break;
                };
                i += 3;
                if x == 0x11 {
                    pos = Some(target(r, c));
                    push(&mut ops, OpKind::SetAddress, start, pos, 0, cols);
                } else {
                    push(&mut ops, OpKind::InsertCursor { row: r, col: c }, start, Some(target(r, c)), 0, cols);
                }
            }
            0x02 => {
                let (Some(&r), Some(&c), Some(&ch)) = (b.get(i + 1), b.get(i + 2), b.get(i + 3)) else {
                    push(&mut ops, OpKind::Truncated(x), start, pos, 0, cols);
                    break;
                };
                i += 4;
                let end = target(r, c);
                let from = pos.unwrap_or(0);
                let cells = (end + 1).saturating_sub(from);
                push(&mut ops, OpKind::Repeat { row: r, col: c, byte: ch }, start, pos, cells, cols);
                pos = Some(from + cells);
            }
            0x12 => {
                let (Some(&r), Some(&c)) = (b.get(i + 1), b.get(i + 2)) else {
                    push(&mut ops, OpKind::Truncated(x), start, pos, 0, cols);
                    break;
                };
                i += 3;
                let mut types = Vec::new();
                while i < n && b[i] < 0x20 && !matches!(b[i], 0x02 | 0x11 | 0x12 | 0x13 | 0x1d | 0x04) {
                    types.push(b[i]);
                    i += 1;
                }
                let end = target(r, c);
                let from = pos.unwrap_or(0);
                let cells = (end + 1).saturating_sub(from);
                push(&mut ops, OpKind::Erase { row: r, col: c, types }, start, pos, cells, cols);
                pos = Some(from + cells);
            }
            0x1d => {
                let (Some(&f0), Some(&f1)) = (b.get(i + 1), b.get(i + 2)) else {
                    push(&mut ops, OpKind::Truncated(x), start, pos, 0, cols);
                    break;
                };
                let ffw = ((f0 as u16) << 8) | f1 as u16;
                i += 3;
                let mut fcws = Vec::new();
                while i + 1 < n && (b[i] & 0xc0) == 0x80 {
                    fcws.push(((b[i] as u16) << 8) | b[i + 1] as u16);
                    i += 2;
                }
                let (Some(&attr), Some(&l0), Some(&l1)) = (b.get(i), b.get(i + 1), b.get(i + 2)) else {
                    push(&mut ops, OpKind::Truncated(x), start, pos, 0, cols);
                    break;
                };
                let len = ((l0 as u16) << 8) | l1 as u16;
                i += 3;
                let mut data = Vec::new();
                while data.len() < len as usize && i < n && (b[i] >= 0x40 || b[i] == 0x00) {
                    data.push(b[i]);
                    i += 1;
                }
                let cells = 1 + data.len();
                push(&mut ops, OpKind::Field { ffw, fcws, attr, len, data }, start, pos, cells, cols);
                pos = pos.map(|p| p + cells);
            }
            0x10 => {
                let (Some(&l0), Some(&l1)) = (b.get(i + 1), b.get(i + 2)) else {
                    push(&mut ops, OpKind::Truncated(x), start, pos, 0, cols);
                    break;
                };
                let len = (((l0 as u16) << 8) | l1 as u16) as usize;
                i += 3;
                let end = (i + len).min(n);
                let cells = end - i;
                push(&mut ops, OpKind::Transparent(b[i..end].to_vec()), start, pos, cells, cols);
                pos = pos.map(|p| p + cells);
                i = end;
            }
            0x20..=0x3f => {
                push(&mut ops, OpKind::Attribute(x), start, pos, 1, cols);
                pos = pos.map(|p| p + 1);
                i += 1;
            }
            _ if x >= 0x40 || x == 0x00 => {
                let end = b[i..].iter().position(|&c| !(c >= 0x40 || c == 0x00)).map_or(n, |p| i + p);
                let cells = end - i;
                push(&mut ops, OpKind::Text(b[i..end].to_vec()), start, pos, cells, cols);
                pos = pos.map(|p| p + cells);
                i = end;
            }
            _ => {
                push(&mut ops, OpKind::Unknown(x), start, pos, 0, cols);
                i += 1;
            }
        }
        // the display's buffer address wraps at the end of its presentation space
        if cells_total > 0 {
            pos = pos.map(|p| if p >= cells_total { p % cells_total } else { p });
        }
    }
    Decoded { ops, cols }
}
