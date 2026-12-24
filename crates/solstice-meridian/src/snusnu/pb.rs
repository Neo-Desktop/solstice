//! The little of protocol buffers' wire format the concentrator's messages need: varints and
//! length-delimited fields, written and read field by field.

/// A message being written.
#[derive(Default)]
pub struct Writer(pub Vec<u8>);

fn varint(out: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        out.push(v as u8 | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

impl Writer {
    pub fn new() -> Writer {
        Writer(Vec::new())
    }

    /// A varint field; zero is the default and is left out, as proto3 does.
    pub fn uint(mut self, field: u32, v: u64) -> Writer {
        if v != 0 {
            varint(&mut self.0, u64::from(field) << 3);
            varint(&mut self.0, v);
        }
        self
    }

    pub fn bool(self, field: u32, v: bool) -> Writer {
        self.uint(field, u64::from(v))
    }

    /// A length-delimited field (bytes, a string or a message), written even when empty when
    /// `always` (a message that must be present, such as an empty `LinkReady`).
    pub fn bytes_always(mut self, field: u32, v: &[u8]) -> Writer {
        varint(&mut self.0, u64::from(field) << 3 | 2);
        varint(&mut self.0, v.len() as u64);
        self.0.extend_from_slice(v);
        self
    }

    pub fn bytes(self, field: u32, v: &[u8]) -> Writer {
        if v.is_empty() {
            self
        } else {
            self.bytes_always(field, v)
        }
    }

    pub fn text(self, field: u32, v: &str) -> Writer {
        self.bytes(field, v.as_bytes())
    }

    pub fn message(self, field: u32, m: Writer) -> Writer {
        self.bytes_always(field, &m.0)
    }

    pub fn done(self) -> Vec<u8> {
        self.0
    }
}

/// One field read: its number and its value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Value<'a> {
    Int(u64),
    Bytes(&'a [u8]),
}

impl<'a> Value<'a> {
    pub fn int(self) -> u64 {
        match self {
            Value::Int(v) => v,
            Value::Bytes(_) => 0,
        }
    }

    pub fn bytes(self) -> &'a [u8] {
        match self {
            Value::Bytes(b) => b,
            Value::Int(_) => &[],
        }
    }

    pub fn text(self) -> String {
        String::from_utf8_lossy(self.bytes()).into_owned()
    }
}

fn read_varint(b: &[u8], at: &mut usize) -> Option<u64> {
    let mut v = 0u64;
    for shift in (0..64).step_by(7) {
        let byte = *b.get(*at)?;
        *at += 1;
        v |= u64::from(byte & 0x7F) << shift;
        if byte & 0x80 == 0 {
            return Some(v);
        }
    }
    None
}

/// A message's fields in order; `None` if it is malformed.  Fixed-width fields (which the
/// concentrator does not use) are skipped.
pub fn fields(b: &[u8]) -> Option<Vec<(u32, Value<'_>)>> {
    let mut out = Vec::new();
    let mut at = 0;
    while at < b.len() {
        let key = read_varint(b, &mut at)?;
        let field = u32::try_from(key >> 3).ok()?;
        match key & 7 {
            0 => out.push((field, Value::Int(read_varint(b, &mut at)?))),
            1 => at = at.checked_add(8).filter(|&e| e <= b.len())?,
            2 => {
                let n = usize::try_from(read_varint(b, &mut at)?).ok()?;
                let end = at.checked_add(n).filter(|&e| e <= b.len())?;
                out.push((field, Value::Bytes(&b[at..end])));
                at = end;
            }
            5 => at = at.checked_add(4).filter(|&e| e <= b.len())?,
            _ => return None,
        }
    }
    Some(out)
}

/// The last value of a field, as proto3 takes it.
pub fn get<'a>(f: &[(u32, Value<'a>)], field: u32) -> Option<Value<'a>> {
    f.iter().rev().find(|(n, _)| *n == field).map(|(_, v)| *v)
}

/// Every value of a repeated field.
pub fn all<'a>(f: &'a [(u32, Value<'a>)], field: u32) -> impl Iterator<Item = Value<'a>> + 'a {
    f.iter().filter(move |(n, _)| *n == field).map(|(_, v)| *v)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_message_reads_back_as_written() {
        let inner = Writer::new().text(1, "NETA").text(2, "B10");
        let m = Writer::new()
            .uint(1, 300)
            .message(3, inner)
            .bool(4, false)
            .bytes(5, &[])
            .bytes_always(6, &[])
            .done();
        // 300 = AC 02; field 4 false and field 5 empty are left out
        assert_eq!(&m[..3], &[0x08, 0xAC, 0x02]);
        let f = fields(&m).unwrap();
        assert_eq!(get(&f, 1), Some(Value::Int(300)));
        assert_eq!(get(&f, 4), None);
        assert_eq!(get(&f, 6), Some(Value::Bytes(&[])));
        let inner = fields(get(&f, 3).unwrap().bytes()).unwrap();
        assert_eq!(get(&inner, 2).unwrap().text(), "B10");
    }

    #[test]
    fn a_truncated_message_is_refused() {
        let m = Writer::new().text(1, "SNUSNU").done();
        assert!(fields(&m[..m.len() - 1]).is_none());
        assert!(fields(&[0x08, 0x80]).is_none());
    }
}
