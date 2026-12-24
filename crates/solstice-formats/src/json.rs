//! JSON: the session's event records and the machine directory's small stores.
//!
//! [`Value::dump`] writes a value on one line and [`Value::dump_pretty`] indented; both spell a
//! document the way the files' other writer does -- `", "` and `": "` between items, every
//! character outside ASCII as a `\u` escape, a float in its shortest form that reads back as
//! itself -- so that a file written here and a file written there are the same bytes.
//! [`parse`] reads a document.  An object keeps its keys in the order written.

use std::fmt;

/// One value of a document.
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    String(String),
    Array(Vec<Value>),
    Object(Object),
}

/// An object: keys and their values, in the order written.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Object {
    entries: Vec<(String, Value)>,
}

impl Object {
    pub fn new() -> Self {
        Object::default()
    }

    /// Set `key`: in place when the object has it, at the end when it does not.
    pub fn set(&mut self, key: &str, value: impl Into<Value>) -> &mut Self {
        let value = value.into();
        match self.entries.iter_mut().find(|(k, _)| k == key) {
            Some((_, slot)) => *slot = value,
            None => self.entries.push((key.to_string(), value)),
        }
        self
    }

    /// The same, for building an object in one expression.
    pub fn with(mut self, key: &str, value: impl Into<Value>) -> Self {
        self.set(key, value);
        self
    }

    pub fn get(&self, key: &str) -> Option<&Value> {
        self.entries.iter().find(|(k, _)| k == key).map(|(_, v)| v)
    }

    pub fn iter(&self) -> impl Iterator<Item = (&str, &Value)> {
        self.entries.iter().map(|(k, v)| (k.as_str(), v))
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

impl From<bool> for Value {
    fn from(v: bool) -> Self {
        Value::Bool(v)
    }
}

impl From<i64> for Value {
    fn from(v: i64) -> Self {
        Value::Int(v)
    }
}

impl From<u64> for Value {
    fn from(v: u64) -> Self {
        match i64::try_from(v) {
            Ok(v) => Value::Int(v),
            Err(_) => Value::Float(v as f64),
        }
    }
}

impl From<f64> for Value {
    fn from(v: f64) -> Self {
        Value::Float(v)
    }
}

impl From<&str> for Value {
    fn from(v: &str) -> Self {
        Value::String(v.to_string())
    }
}

impl From<String> for Value {
    fn from(v: String) -> Self {
        Value::String(v)
    }
}

impl From<Object> for Value {
    fn from(v: Object) -> Self {
        Value::Object(v)
    }
}

impl<T: Into<Value>> From<Vec<T>> for Value {
    fn from(v: Vec<T>) -> Self {
        Value::Array(v.into_iter().map(Into::into).collect())
    }
}

impl<T: Into<Value>> From<Option<T>> for Value {
    fn from(v: Option<T>) -> Self {
        v.map_or(Value::Null, Into::into)
    }
}

impl Value {
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::String(s) => Some(s),
            _ => None,
        }
    }

    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Value::Int(n) => Some(*n),
            _ => None,
        }
    }

    /// The number, an integer or a float.
    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Value::Int(n) => Some(*n as f64),
            Value::Float(f) => Some(*f),
            _ => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Value::Bool(b) => Some(*b),
            _ => None,
        }
    }

    pub fn as_array(&self) -> Option<&[Value]> {
        match self {
            Value::Array(a) => Some(a),
            _ => None,
        }
    }

    pub fn as_object(&self) -> Option<&Object> {
        match self {
            Value::Object(o) => Some(o),
            _ => None,
        }
    }

    /// The value under `key`, when this is an object that has it.
    pub fn get(&self, key: &str) -> Option<&Value> {
        self.as_object().and_then(|o| o.get(key))
    }

    /// The document on one line.
    pub fn dump(&self) -> String {
        let mut out = String::new();
        self.write(&mut out, None, 0);
        out
    }

    /// The document indented by `indent` blanks a level, one item to a line.
    pub fn dump_pretty(&self, indent: usize) -> String {
        let mut out = String::new();
        self.write(&mut out, Some(indent), 0);
        out
    }

    fn write(&self, out: &mut String, indent: Option<usize>, depth: usize) {
        let line = |out: &mut String, depth: usize| {
            if let Some(n) = indent {
                out.push('\n');
                out.push_str(&" ".repeat(n * depth));
            }
        };
        let between = if indent.is_some() { "," } else { ", " };
        match self {
            Value::Null => out.push_str("null"),
            Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
            Value::Int(n) => out.push_str(&n.to_string()),
            Value::Float(f) => out.push_str(&float_repr(*f)),
            Value::String(s) => string(out, s),
            Value::Array(a) if a.is_empty() => out.push_str("[]"),
            Value::Array(a) => {
                out.push('[');
                for (i, v) in a.iter().enumerate() {
                    if i > 0 {
                        out.push_str(between);
                    }
                    line(out, depth + 1);
                    v.write(out, indent, depth + 1);
                }
                line(out, depth);
                out.push(']');
            }
            Value::Object(o) if o.is_empty() => out.push_str("{}"),
            Value::Object(o) => {
                out.push('{');
                for (i, (k, v)) in o.iter().enumerate() {
                    if i > 0 {
                        out.push_str(between);
                    }
                    line(out, depth + 1);
                    string(out, k);
                    out.push_str(": ");
                    v.write(out, indent, depth + 1);
                }
                line(out, depth);
                out.push('}');
            }
        }
    }
}

/// `s` as a JSON string literal, every character outside printable ASCII escaped: what
/// `json.dumps(s)` writes.
pub fn quoted(s: &str) -> String {
    let mut out = String::new();
    string(&mut out, s);
    out
}

/// `s` as a JSON string, every character outside printable ASCII escaped.
fn string(out: &mut String, s: &str) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            ' '..='~' => out.push(c),
            _ => {
                let mut units = [0u16; 2];
                for unit in c.encode_utf16(&mut units) {
                    out.push_str(&format!("\\u{unit:04x}"));
                }
            }
        }
    }
    out.push('"');
}

/// A float in its shortest form that reads back as itself: plain digits with a decimal point
/// for an exponent of -4 up to 15, an exponent of at least two digits outside that.
pub fn float_repr(f: f64) -> String {
    if f.is_nan() {
        return "NaN".to_string();
    }
    if f.is_infinite() {
        return if f > 0.0 { "Infinity" } else { "-Infinity" }.to_string();
    }
    // The shortest digits, as d.ddd and a decimal exponent.
    let sci = format!("{f:e}");
    let (mantissa, exp) = sci.split_once('e').expect("an exponent");
    let exp: i32 = exp.parse().expect("a decimal exponent");
    let (sign, mantissa) = match mantissa.strip_prefix('-') {
        Some(m) => ("-", m),
        None => ("", mantissa),
    };
    let digits: String = mantissa.chars().filter(|c| *c != '.').collect();
    if (-4..16).contains(&exp) {
        let body = if exp < 0 {
            format!("0.{}{digits}", "0".repeat((-exp - 1) as usize))
        } else if digits.len() as i32 <= exp + 1 {
            format!("{digits}{}.0", "0".repeat((exp + 1) as usize - digits.len()))
        } else {
            format!("{}.{}", &digits[..(exp + 1) as usize], &digits[(exp + 1) as usize..])
        };
        return format!("{sign}{body}");
    }
    let frac = if digits.len() > 1 { format!(".{}", &digits[1..]) } else { String::new() };
    format!("{sign}{}{frac}e{}{:02}", &digits[..1], if exp < 0 { '-' } else { '+' }, exp.abs())
}

/// Why a document does not parse, and the character offset it stops at.
#[derive(Clone, Debug, PartialEq)]
pub struct Error {
    pub at: usize,
    pub message: String,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} (at character {})", self.message, self.at)
    }
}

impl std::error::Error for Error {}

/// The deepest nesting of arrays and objects a document may have: deeper is refused, so a
/// hostile document cannot exhaust the stack of the parser (or of the value's drop).
pub const DEPTH_MAX: usize = 64;

/// Read a document.
pub fn parse(text: &str) -> Result<Value, Error> {
    let mut p = Parser { chars: text.chars().collect(), at: 0, depth: 0 };
    p.blanks();
    let v = p.value()?;
    p.blanks();
    if p.at < p.chars.len() {
        return p.err("text after the document");
    }
    Ok(v)
}

struct Parser {
    chars: Vec<char>,
    at: usize,
    /// The arrays and objects open at `at`.
    depth: usize,
}

impl Parser {
    fn err<T>(&self, message: &str) -> Result<T, Error> {
        Err(Error { at: self.at, message: message.to_string() })
    }

    fn peek(&self) -> Option<char> {
        self.chars.get(self.at).copied()
    }

    fn blanks(&mut self) {
        while matches!(self.peek(), Some(' ') | Some('\t') | Some('\n') | Some('\r')) {
            self.at += 1;
        }
    }

    fn word(&mut self, word: &str, value: Value) -> Result<Value, Error> {
        if word.chars().enumerate().all(|(i, c)| self.chars.get(self.at + i) == Some(&c)) {
            self.at += word.len();
            Ok(value)
        } else {
            self.err("expected a value")
        }
    }

    fn value(&mut self) -> Result<Value, Error> {
        if matches!(self.peek(), Some('[') | Some('{')) {
            if self.depth >= DEPTH_MAX {
                return self.err(&format!("nested more than {DEPTH_MAX} deep"));
            }
            self.depth += 1;
            let v = self.nested();
            self.depth -= 1;
            return v;
        }
        self.nested()
    }

    fn nested(&mut self) -> Result<Value, Error> {
        match self.peek() {
            None => self.err("expected a value, found the end of the document"),
            Some('n') => self.word("null", Value::Null),
            Some('t') => self.word("true", Value::Bool(true)),
            Some('f') => self.word("false", Value::Bool(false)),
            Some('N') => self.word("NaN", Value::Float(f64::NAN)),
            Some('I') => self.word("Infinity", Value::Float(f64::INFINITY)),
            Some('"') => self.string().map(Value::String),
            Some('[') => {
                self.at += 1;
                let mut items = Vec::new();
                self.blanks();
                if self.peek() == Some(']') {
                    self.at += 1;
                    return Ok(Value::Array(items));
                }
                loop {
                    self.blanks();
                    items.push(self.value()?);
                    self.blanks();
                    match self.peek() {
                        Some(',') => self.at += 1,
                        Some(']') => {
                            self.at += 1;
                            return Ok(Value::Array(items));
                        }
                        _ => return self.err("expected , or ] in an array"),
                    }
                }
            }
            Some('{') => {
                self.at += 1;
                let mut object = Object::new();
                self.blanks();
                if self.peek() == Some('}') {
                    self.at += 1;
                    return Ok(Value::Object(object));
                }
                loop {
                    self.blanks();
                    if self.peek() != Some('"') {
                        return self.err("expected a key");
                    }
                    let key = self.string()?;
                    self.blanks();
                    if self.peek() != Some(':') {
                        return self.err("expected : after a key");
                    }
                    self.at += 1;
                    self.blanks();
                    let value = self.value()?;
                    object.set(&key, value);
                    self.blanks();
                    match self.peek() {
                        Some(',') => self.at += 1,
                        Some('}') => {
                            self.at += 1;
                            return Ok(Value::Object(object));
                        }
                        _ => return self.err("expected , or } in an object"),
                    }
                }
            }
            Some(_) => self.number(),
        }
    }

    fn number(&mut self) -> Result<Value, Error> {
        let start = self.at;
        while matches!(self.peek(), Some(c) if c.is_ascii_digit() || matches!(c, '-' | '+' | '.' | 'e' | 'E')) {
            self.at += 1;
        }
        let text: String = self.chars[start..self.at].iter().collect();
        if text == "-" && self.peek() == Some('I') {
            return self.word("Infinity", Value::Float(f64::NEG_INFINITY));
        }
        if !text.contains(['.', 'e', 'E']) {
            if let Ok(n) = text.parse::<i64>() {
                return Ok(Value::Int(n));
            }
        }
        match text.parse::<f64>() {
            Ok(f) if !text.is_empty() => Ok(Value::Float(f)),
            _ => {
                self.at = start;
                self.err("expected a value")
            }
        }
    }

    fn hex4(&mut self) -> Result<u32, Error> {
        let mut code = 0;
        for _ in 0..4 {
            match self.peek().and_then(|c| c.to_digit(16)) {
                Some(d) => code = code * 16 + d,
                None => return self.err("a \\u escape needs four hex digits"),
            }
            self.at += 1;
        }
        Ok(code)
    }

    fn string(&mut self) -> Result<String, Error> {
        self.at += 1;
        let mut out = String::new();
        loop {
            let Some(c) = self.peek() else { return self.err("a string is not closed") };
            self.at += 1;
            match c {
                '"' => return Ok(out),
                '\\' => {
                    let Some(e) = self.peek() else { return self.err("a string is not closed") };
                    self.at += 1;
                    match e {
                        '"' | '\\' | '/' => out.push(e),
                        'n' => out.push('\n'),
                        'r' => out.push('\r'),
                        't' => out.push('\t'),
                        'b' => out.push('\u{8}'),
                        'f' => out.push('\u{c}'),
                        'u' => {
                            let mut code = self.hex4()?;
                            // a surrogate pair is one character
                            if (0xD800..0xDC00).contains(&code) && self.peek() == Some('\\') && self.chars.get(self.at + 1) == Some(&'u') {
                                self.at += 2;
                                let low = self.hex4()?;
                                code = 0x10000 + ((code - 0xD800) << 10) + (low.wrapping_sub(0xDC00) & 0x3FF);
                            }
                            out.push(char::from_u32(code).unwrap_or('\u{fffd}'));
                        }
                        _ => return self.err("not an escape"),
                    }
                }
                c => out.push(c),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_event_record_is_written_the_way_its_other_writer_writes_it() {
        let rec = Object::new()
            .with("wall", 12.5)
            .with("step", 41_871_424u64)
            .with("kind", "SRC")
            .with("text", "C600 4031 \u{bb} \"quoted\" \\ tab\there")
            .with("source", "machine")
            .with("copy", true)
            .with("block", vec!["== STOP", "   exit     0 (CAP)"])
            .with("none", Value::Null);
        assert_eq!(
            Value::Object(rec).dump(),
            "{\"wall\": 12.5, \"step\": 41871424, \"kind\": \"SRC\", \"text\": \"C600 4031 \\u00bb \\\"quoted\\\" \\\\ \
             tab\\there\", \"source\": \"machine\", \"copy\": true, \"block\": [\"== STOP\", \"   exit     0 (CAP)\"], \
             \"none\": null}"
        );
        let mut o = Object::new().with("a", 1i64).with("b", 2i64);
        o.set("a", 3i64);
        assert_eq!(Value::Object(o).dump(), "{\"a\": 3, \"b\": 2}");
        assert_eq!(Value::String("\u{1f600}\u{7f}\u{1}".into()).dump(), "\"\\ud83d\\ude00\\u007f\\u0001\"");
    }

    #[test]
    fn floats_are_the_shortest_form_that_reads_back() {
        for (f, text) in [
            (0.0, "0.0"),
            (12.0, "12.0"),
            (0.001, "0.001"),
            (1.234, "1.234"),
            (-2.5, "-2.5"),
            (1e-5, "1e-05"),
            (0.0001, "0.0001"),
            (123456789.125, "123456789.125"),
            (1e15, "1000000000000000.0"),
            (1e16, "1e+16"),
            (1.5e300, "1.5e+300"),
            (2.5e-7, "2.5e-07"),
        ] {
            assert_eq!(float_repr(f), text);
            assert_eq!(text.parse::<f64>().unwrap(), f);
        }
    }

    #[test]
    fn an_indented_document_has_one_item_to_a_line() {
        let doc = Value::Object(
            Object::new().with("serial", "10-12345").with("words", vec![1i64, 2]).with("empty", Value::Array(vec![])).with(
                "inner",
                Object::new().with("x", Value::Null),
            ),
        );
        assert_eq!(
            doc.dump_pretty(2),
            "{\n  \"serial\": \"10-12345\",\n  \"words\": [\n    1,\n    2\n  ],\n  \"empty\": [],\n  \"inner\": {\n    \"x\": null\n  }\n}"
        );
        assert_eq!(parse(&doc.dump_pretty(2)).unwrap(), doc);
        assert_eq!(parse(&doc.dump()).unwrap(), doc);
    }

    #[test]
    fn a_document_reads_back_and_what_is_not_one_says_where() {
        let v = parse(" {\"a\": [1, -2.5e3, true, null, \"x\\u00e9\\ud83d\\ude00\\n\"], \"b\": {}} ").unwrap();
        let a = v.get("a").unwrap().as_array().unwrap();
        assert_eq!(a[0].as_i64(), Some(1));
        assert_eq!(a[1].as_f64(), Some(-2500.0));
        assert_eq!((a[2].as_bool(), &a[3]), (Some(true), &Value::Null));
        assert_eq!(a[4].as_str(), Some("x\u{e9}\u{1f600}\n"));
        assert!(v.get("b").unwrap().as_object().unwrap().is_empty());
        assert_eq!(parse("{\"a\": 1} x").unwrap_err().message, "text after the document");
        assert_eq!(parse("{\"a\" 1}").unwrap_err().at, 5);
        assert!(parse("[1, 2").is_err() && parse("\"open").is_err() && parse("nul").is_err() && parse("").is_err());
    }

    #[test]
    fn nesting_deeper_than_the_limit_is_refused() {
        let nest = |n: usize| format!("{}1{}", "[".repeat(n), "]".repeat(n));
        assert!(parse(&nest(DEPTH_MAX)).is_ok());
        let e = parse(&nest(DEPTH_MAX + 1)).unwrap_err();
        assert_eq!((e.at, e.message.as_str()), (DEPTH_MAX, "nested more than 64 deep"));
        assert!(parse(&format!("{}{}", "{\"a\":".repeat(DEPTH_MAX), "{}")).is_err(), "objects count too");
        // a million brackets: refused, not a stack overflow
        assert!(parse(&"[".repeat(1_000_000)).is_err());
    }
}
