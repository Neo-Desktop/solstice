//! The machine's state as a file: `machine.state`, a sequence of named, versioned sections,
//! each checked by its SHA-256, written and read by the crate that owns the state.
//!
//! ```text
//! "SOLSTATE"  u32 format (1)  u32 section count
//! per section:  u16 tag length, tag (UTF-8)  u16 version  u64 payload length  payload  sha256(payload)
//! ```
//!
//! Every integer is little-endian.  A payload is whatever its owner writes through a
//! [`Writer`]: integers, length-prefixed bytes and strings, and the [`State`] encoding of the
//! standard containers (a length, then the elements; a map's entries in key order, so the same
//! state writes the same bytes).  A [`Reader`] reads it back and refuses, naming the section,
//! a payload that ends early or has bytes left over.

use crate::sha256::{self, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::hash::Hash;
use std::io::{self, Write};

pub const MAGIC: &[u8; 8] = b"SOLSTATE";
pub const FORMAT: u32 = 1;

/// A state that cannot be written or read back, and why, naming what.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StateError(pub String);

impl std::fmt::Display for StateError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl StateError {
    pub fn new(s: impl Into<String>) -> Self {
        StateError(s.into())
    }
}

/// A payload being written.  `layout` is the version of an enclosing section whose layout a
/// nested writer follows (a controller's state inside the bus's `BUS_`): `None` is the current
/// one.
#[derive(Default)]
pub struct Writer {
    buf: Vec<u8>,
    layout: Option<u16>,
}

impl Writer {
    pub fn new() -> Self {
        Writer::default()
    }

    /// A writer that writes the layout of version `layout` of its enclosing section.
    pub fn with_layout(layout: u16) -> Self {
        Writer { buf: Vec::new(), layout: Some(layout) }
    }

    /// The enclosing section's version this payload is written at; `None`: the current one.
    pub fn layout(&self) -> Option<u16> {
        self.layout
    }

    pub fn u8(&mut self, v: u8) {
        self.buf.push(v);
    }
    pub fn u16(&mut self, v: u16) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }
    pub fn u32(&mut self, v: u32) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }
    pub fn u64(&mut self, v: u64) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }
    pub fn i64(&mut self, v: i64) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }
    pub fn bool(&mut self, v: bool) {
        self.buf.push(v as u8);
    }
    /// A length or a count.
    pub fn count(&mut self, n: usize) {
        self.u64(n as u64);
    }
    /// Bytes, length first.
    pub fn bytes(&mut self, b: &[u8]) {
        self.count(b.len());
        self.buf.extend_from_slice(b);
    }
    /// Bytes as they are, no length: the reader must know how many.
    pub fn raw(&mut self, b: &[u8]) {
        self.buf.extend_from_slice(b);
    }
    pub fn str(&mut self, s: &str) {
        self.bytes(s.as_bytes());
    }
    /// Any [`State`] value.
    pub fn put<T: State>(&mut self, v: &T) {
        v.put(self);
    }
    pub fn size(&self) -> usize {
        self.buf.len()
    }
    pub fn into_bytes(self) -> Vec<u8> {
        self.buf
    }
}

/// A payload being read: `what` names it in every refusal.
/// `layout` is as [`Writer`]'s: the enclosing section's version the payload was written at.
pub struct Reader<'a> {
    buf: &'a [u8],
    pos: usize,
    what: String,
    layout: Option<u16>,
}

impl<'a> Reader<'a> {
    pub fn new(buf: &'a [u8], what: &str) -> Self {
        Reader { buf, pos: 0, what: what.to_string(), layout: None }
    }

    /// A reader of a payload written at version `layout` of its enclosing section.
    pub fn with_layout(buf: &'a [u8], what: &str, layout: u16) -> Self {
        Reader { layout: Some(layout), ..Reader::new(buf, what) }
    }

    /// The enclosing section's version this payload was written at; `None`: the current one.
    pub fn layout(&self) -> Option<u16> {
        self.layout
    }

    /// A refusal naming this payload and where in it.
    pub fn error(&self, why: &str) -> StateError {
        StateError(format!("{}: {why} (at byte {} of {})", self.what, self.pos, self.buf.len()))
    }

    pub fn take(&mut self, n: usize) -> Result<&'a [u8], StateError> {
        if self.buf.len() - self.pos < n {
            return Err(self.error(&format!("ends early: {n} more bytes wanted")));
        }
        let s = &self.buf[self.pos..self.pos + n];
        self.pos += n;
        Ok(s)
    }

    fn array<const N: usize>(&mut self) -> Result<[u8; N], StateError> {
        let mut a = [0u8; N];
        a.copy_from_slice(self.take(N)?);
        Ok(a)
    }

    pub fn u8(&mut self) -> Result<u8, StateError> {
        Ok(self.take(1)?[0])
    }
    pub fn u16(&mut self) -> Result<u16, StateError> {
        Ok(u16::from_le_bytes(self.array()?))
    }
    pub fn u32(&mut self) -> Result<u32, StateError> {
        Ok(u32::from_le_bytes(self.array()?))
    }
    pub fn u64(&mut self) -> Result<u64, StateError> {
        Ok(u64::from_le_bytes(self.array()?))
    }
    pub fn i64(&mut self) -> Result<i64, StateError> {
        Ok(i64::from_le_bytes(self.array()?))
    }
    pub fn bool(&mut self) -> Result<bool, StateError> {
        match self.u8()? {
            0 => Ok(false),
            1 => Ok(true),
            b => Err(self.error(&format!("a flag reads {b}"))),
        }
    }
    /// A length or a count, refused when more than the bytes left could hold.
    pub fn count(&mut self) -> Result<usize, StateError> {
        let n = self.u64()?;
        if n > (self.buf.len() - self.pos) as u64 * 8 + 64 {
            return Err(self.error(&format!("a length of {n} is more than the payload holds")));
        }
        Ok(n as usize)
    }
    pub fn bytes(&mut self) -> Result<&'a [u8], StateError> {
        let n = self.count()?;
        self.take(n)
    }
    pub fn str(&mut self) -> Result<String, StateError> {
        let b = self.bytes()?;
        String::from_utf8(b.to_vec()).map_err(|_| self.error("a string is not UTF-8"))
    }
    /// Any [`State`] value.
    pub fn get<T: State>(&mut self) -> Result<T, StateError> {
        T::get(self)
    }
    /// A value read over `v` in place.
    pub fn get_into<T: State>(&mut self, v: &mut T) -> Result<(), StateError> {
        *v = T::get(self)?;
        Ok(())
    }
    /// Bytes not yet read.
    pub fn remaining(&self) -> usize {
        self.buf.len() - self.pos
    }
    /// The payload is read: refused when bytes are left over (a writer and a reader that
    /// disagree).
    pub fn finish(&self) -> Result<(), StateError> {
        if self.remaining() != 0 {
            return Err(self.error(&format!("{} byte(s) left unread", self.remaining())));
        }
        Ok(())
    }
}

/// A value with a state encoding: written by `put`, read back whole by `get`.
pub trait State: Sized {
    fn put(&self, w: &mut Writer);
    fn get(r: &mut Reader) -> Result<Self, StateError>;
}

macro_rules! int_state {
    ($($t:ty => $put:ident, $get:ident, $via:ty);* $(;)?) => {$(
        impl State for $t {
            fn put(&self, w: &mut Writer) {
                w.$put(*self as $via);
            }
            fn get(r: &mut Reader) -> Result<Self, StateError> {
                let v = r.$get()?;
                <$t>::try_from(v).map_err(|_| r.error(concat!("a value out of range for ", stringify!($t))))
            }
        }
    )*};
}

int_state! {
    u8 => u8, u8, u8;
    u16 => u16, u16, u16;
    u32 => u32, u32, u32;
    u64 => u64, u64, u64;
    usize => u64, u64, u64;
    i64 => i64, i64, i64;
}

impl State for i32 {
    fn put(&self, w: &mut Writer) {
        w.u32(*self as u32);
    }
    fn get(r: &mut Reader) -> Result<Self, StateError> {
        Ok(r.u32()? as i32)
    }
}

impl State for i16 {
    fn put(&self, w: &mut Writer) {
        w.u16(*self as u16);
    }
    fn get(r: &mut Reader) -> Result<Self, StateError> {
        Ok(r.u16()? as i16)
    }
}

impl State for i8 {
    fn put(&self, w: &mut Writer) {
        w.u8(*self as u8);
    }
    fn get(r: &mut Reader) -> Result<Self, StateError> {
        Ok(r.u8()? as i8)
    }
}

impl State for u128 {
    fn put(&self, w: &mut Writer) {
        w.raw(&self.to_le_bytes());
    }
    fn get(r: &mut Reader) -> Result<Self, StateError> {
        Ok(u128::from_le_bytes(r.array()?))
    }
}

impl State for i128 {
    fn put(&self, w: &mut Writer) {
        w.raw(&self.to_le_bytes());
    }
    fn get(r: &mut Reader) -> Result<Self, StateError> {
        Ok(i128::from_le_bytes(r.array()?))
    }
}

impl State for bool {
    fn put(&self, w: &mut Writer) {
        w.bool(*self);
    }
    fn get(r: &mut Reader) -> Result<Self, StateError> {
        r.bool()
    }
}

impl State for f64 {
    fn put(&self, w: &mut Writer) {
        w.u64(self.to_bits());
    }
    fn get(r: &mut Reader) -> Result<Self, StateError> {
        Ok(f64::from_bits(r.u64()?))
    }
}

impl State for f32 {
    fn put(&self, w: &mut Writer) {
        w.u32(self.to_bits());
    }
    fn get(r: &mut Reader) -> Result<Self, StateError> {
        Ok(f32::from_bits(r.u32()?))
    }
}

impl State for char {
    fn put(&self, w: &mut Writer) {
        w.u32(*self as u32);
    }
    fn get(r: &mut Reader) -> Result<Self, StateError> {
        let v = r.u32()?;
        char::from_u32(v).ok_or_else(|| r.error("not a character"))
    }
}

impl State for () {
    fn put(&self, _: &mut Writer) {}
    fn get(_: &mut Reader) -> Result<Self, StateError> {
        Ok(())
    }
}

impl State for String {
    fn put(&self, w: &mut Writer) {
        w.str(self);
    }
    fn get(r: &mut Reader) -> Result<Self, StateError> {
        r.str()
    }
}

/// A `&'static str` (a name from a fixed set, kept by reference in the model) reads back as the
/// one interned copy of its text: each distinct text is allocated once per process.
impl State for &'static str {
    fn put(&self, w: &mut Writer) {
        w.str(self);
    }
    fn get(r: &mut Reader) -> Result<Self, StateError> {
        let s = r.str()?;
        Ok(intern(&s))
    }
}

/// The one `&'static` copy of `s`.
pub fn intern(s: &str) -> &'static str {
    use std::sync::Mutex;
    static TABLE: Mutex<BTreeSet<&'static str>> = Mutex::new(BTreeSet::new());
    let mut t = TABLE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(&k) = t.get(s) {
        return k;
    }
    let k: &'static str = Box::leak(s.to_string().into_boxed_str());
    t.insert(k);
    k
}

impl State for std::path::PathBuf {
    fn put(&self, w: &mut Writer) {
        w.str(&self.to_string_lossy());
    }
    fn get(r: &mut Reader) -> Result<Self, StateError> {
        Ok(std::path::PathBuf::from(r.str()?))
    }
}

impl<T: State> State for Option<T> {
    fn put(&self, w: &mut Writer) {
        match self {
            None => w.u8(0),
            Some(v) => {
                w.u8(1);
                v.put(w);
            }
        }
    }
    fn get(r: &mut Reader) -> Result<Self, StateError> {
        match r.u8()? {
            0 => Ok(None),
            1 => Ok(Some(T::get(r)?)),
            b => Err(r.error(&format!("an option reads {b}"))),
        }
    }
}

impl<T: State> State for Box<T> {
    fn put(&self, w: &mut Writer) {
        (**self).put(w);
    }
    fn get(r: &mut Reader) -> Result<Self, StateError> {
        Ok(Box::new(T::get(r)?))
    }
}

impl<T: State + Copy> State for std::cell::Cell<T> {
    fn put(&self, w: &mut Writer) {
        self.get().put(w);
    }
    fn get(r: &mut Reader) -> Result<Self, StateError> {
        Ok(std::cell::Cell::new(T::get(r)?))
    }
}

impl<T: State> State for Vec<T> {
    fn put(&self, w: &mut Writer) {
        w.count(self.len());
        for v in self {
            v.put(w);
        }
    }
    fn get(r: &mut Reader) -> Result<Self, StateError> {
        let n = r.count()?;
        let mut v = Vec::with_capacity(n.min(1 << 16));
        for _ in 0..n {
            v.push(T::get(r)?);
        }
        Ok(v)
    }
}

impl<T: State> State for VecDeque<T> {
    fn put(&self, w: &mut Writer) {
        w.count(self.len());
        for v in self {
            v.put(w);
        }
    }
    fn get(r: &mut Reader) -> Result<Self, StateError> {
        Ok(Vec::<T>::get(r)?.into())
    }
}

impl<T: State, const N: usize> State for [T; N] {
    fn put(&self, w: &mut Writer) {
        for v in self {
            v.put(w);
        }
    }
    fn get(r: &mut Reader) -> Result<Self, StateError> {
        let mut v = Vec::with_capacity(N);
        for _ in 0..N {
            v.push(T::get(r)?);
        }
        v.try_into().map_err(|_| r.error("an array of the wrong length"))
    }
}

impl<K: State + Ord, V: State> State for BTreeMap<K, V> {
    fn put(&self, w: &mut Writer) {
        w.count(self.len());
        for (k, v) in self {
            k.put(w);
            v.put(w);
        }
    }
    fn get(r: &mut Reader) -> Result<Self, StateError> {
        let n = r.count()?;
        let mut m = BTreeMap::new();
        for _ in 0..n {
            let k = K::get(r)?;
            m.insert(k, V::get(r)?);
        }
        Ok(m)
    }
}

impl<K: State + Ord> State for BTreeSet<K> {
    fn put(&self, w: &mut Writer) {
        w.count(self.len());
        for k in self {
            k.put(w);
        }
    }
    fn get(r: &mut Reader) -> Result<Self, StateError> {
        Ok(Vec::<K>::get(r)?.into_iter().collect())
    }
}

/// A hash map writes its entries in key order, so one state is one byte string.
impl<K: State + Ord + Hash + Eq, V: State, S: std::hash::BuildHasher + Default> State for HashMap<K, V, S> {
    fn put(&self, w: &mut Writer) {
        let mut keys: Vec<&K> = self.keys().collect();
        keys.sort();
        w.count(keys.len());
        for k in keys {
            k.put(w);
            self[k].put(w);
        }
    }
    fn get(r: &mut Reader) -> Result<Self, StateError> {
        let n = r.count()?;
        let mut m = HashMap::with_capacity_and_hasher(n.min(1 << 16), S::default());
        for _ in 0..n {
            let k = K::get(r)?;
            m.insert(k, V::get(r)?);
        }
        Ok(m)
    }
}

impl<K: State + Ord + Hash + Eq, S: std::hash::BuildHasher + Default> State for HashSet<K, S> {
    fn put(&self, w: &mut Writer) {
        let mut keys: Vec<&K> = self.iter().collect();
        keys.sort();
        w.count(keys.len());
        for k in keys {
            k.put(w);
        }
    }
    fn get(r: &mut Reader) -> Result<Self, StateError> {
        let n = r.count()?;
        let mut m = HashSet::with_capacity_and_hasher(n.min(1 << 16), S::default());
        for _ in 0..n {
            m.insert(K::get(r)?);
        }
        Ok(m)
    }
}

macro_rules! tuple_state {
    ($(($($n:tt $t:ident),+))*) => {$(
        impl<$($t: State),+> State for ($($t,)+) {
            fn put(&self, w: &mut Writer) {
                $(self.$n.put(w);)+
            }
            fn get(r: &mut Reader) -> Result<Self, StateError> {
                Ok(($($t::get(r)?,)+))
            }
        }
    )*};
}

tuple_state! {
    (0 A)
    (0 A, 1 B)
    (0 A, 1 B, 2 C)
    (0 A, 1 B, 2 C, 3 D)
    (0 A, 1 B, 2 C, 3 D, 4 E)
    (0 A, 1 B, 2 C, 3 D, 4 E, 5 F)
}

/// [`State`] for a struct, field by field, in the order named.  Every field must be named --
/// the struct literal `get` builds will not compile otherwise -- or listed after `skip` with the
/// expression it is rebuilt from (a host resource, a cache, a ledger).
///
/// ```ignore
/// state_struct!(Ring { base, slot });
/// state_struct!(Port { queue, sent } skip { socket = None });
/// ```
#[macro_export]
macro_rules! state_struct {
    ($t:ident { $($f:ident),* $(,)? }) => {
        $crate::state_struct!($t { $($f),* } skip {});
    };
    ($t:ident { $($f:ident),* $(,)? } skip { $($s:ident = $e:expr),* $(,)? }) => {
        impl $crate::state::State for $t {
            #[allow(unused_variables)]
            fn put(&self, w: &mut $crate::state::Writer) {
                $( $crate::state::State::put(&self.$f, w); )*
            }
            #[allow(unused_variables)]
            fn get(r: &mut $crate::state::Reader) -> Result<Self, $crate::state::StateError> {
                Ok($t { $( $f: $crate::state::State::get(r)?, )* $( $s: $e, )* })
            }
        }
    };
}

/// [`State`] for an enum whose variants carry nothing: its index in the list given, a byte.
#[macro_export]
macro_rules! state_enum {
    ($t:ident { $($v:ident),+ $(,)? }) => {
        impl $crate::state::State for $t {
            fn put(&self, w: &mut $crate::state::Writer) {
                let all = [$($t::$v),+];
                let i = all.iter().position(|x| x == self).expect("a listed variant");
                w.u8(i as u8);
            }
            fn get(r: &mut $crate::state::Reader) -> Result<Self, $crate::state::StateError> {
                let all = [$($t::$v),+];
                let i = r.u8()? as usize;
                all.get(i).cloned().ok_or_else(|| r.error(concat!("not a ", stringify!($t))))
            }
        }
    };
}

/// One section of a state file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Section {
    pub tag: String,
    pub version: u16,
    pub payload: Vec<u8>,
}

/// A state file being composed: its sections in the order added.
#[derive(Default)]
pub struct File {
    pub sections: Vec<Section>,
}

impl File {
    pub fn new() -> Self {
        File::default()
    }

    /// A section written by `f`.  A tag already present is a programming error, refused.
    pub fn section(&mut self, tag: &str, version: u16, f: impl FnOnce(&mut Writer)) -> Result<(), StateError> {
        let mut w = Writer::new();
        f(&mut w);
        self.add(tag, version, w.into_bytes())
    }

    pub fn add(&mut self, tag: &str, version: u16, payload: Vec<u8>) -> Result<(), StateError> {
        if self.sections.iter().any(|s| s.tag == tag) {
            return Err(StateError(format!("section {tag} written twice")));
        }
        if tag.is_empty() || tag.len() > 64 {
            return Err(StateError(format!("section tag {tag:?} is empty or longer than 64 bytes")));
        }
        self.sections.push(Section { tag: tag.to_string(), version, payload });
        Ok(())
    }

    /// The file's length in bytes.
    pub fn len(&self) -> u64 {
        16 + self.sections.iter().map(|s| 2 + s.tag.len() as u64 + 2 + 8 + s.payload.len() as u64 + 32).sum::<u64>()
    }

    pub fn is_empty(&self) -> bool {
        self.sections.is_empty()
    }

    /// The file, written to `out`.  Returns each section's (tag, version, length, sha256 hex).
    pub fn write_to(&self, out: &mut dyn Write) -> io::Result<Vec<(String, u16, u64, String)>> {
        out.write_all(MAGIC)?;
        out.write_all(&FORMAT.to_le_bytes())?;
        out.write_all(&(self.sections.len() as u32).to_le_bytes())?;
        let mut table = Vec::new();
        for s in &self.sections {
            out.write_all(&(s.tag.len() as u16).to_le_bytes())?;
            out.write_all(s.tag.as_bytes())?;
            out.write_all(&s.version.to_le_bytes())?;
            out.write_all(&(s.payload.len() as u64).to_le_bytes())?;
            out.write_all(&s.payload)?;
            let mut h = Sha256::new();
            h.update(&s.payload);
            let d = h.finish();
            out.write_all(&d)?;
            table.push((s.tag.clone(), s.version, s.payload.len() as u64, sha256::hex(&d)));
        }
        Ok(table)
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        let mut v = Vec::with_capacity(self.len() as usize);
        self.write_to(&mut v).expect("a vector takes every write");
        v
    }
}

/// One section of a parsed state file, its payload checked against its digest.
#[derive(Clone, Debug)]
pub struct SectionRef<'a> {
    pub tag: String,
    pub version: u16,
    pub payload: &'a [u8],
    pub sha256: String,
}

impl<'a> SectionRef<'a> {
    /// A reader over the payload, refused when the version is not one `known` lists.
    pub fn reader(&self, known: &[u16]) -> Result<Reader<'a>, StateError> {
        if !known.contains(&self.version) {
            return Err(StateError(format!(
                "section {} is version {}; this engine reads {:?}",
                self.tag, self.version, known
            )));
        }
        Ok(Reader::new(self.payload, &format!("section {}", self.tag)))
    }
}

/// A state file read and checked: every section's digest matches, nothing follows the last.
pub struct Parsed<'a> {
    pub format: u32,
    pub sections: Vec<SectionRef<'a>>,
}

impl<'a> Parsed<'a> {
    pub fn parse(buf: &'a [u8]) -> Result<Parsed<'a>, StateError> {
        let mut r = Reader::new(buf, "the state file");
        if r.take(8)? != MAGIC {
            return Err(StateError("not a state file (no SOLSTATE magic)".to_string()));
        }
        let format = r.u32()?;
        if format != FORMAT {
            return Err(StateError(format!("state file format {format}; this engine reads {FORMAT}")));
        }
        let n = r.u32()?;
        let mut sections = Vec::new();
        for _ in 0..n {
            let tl = r.u16()? as usize;
            let tag = String::from_utf8(r.take(tl)?.to_vec()).map_err(|_| r.error("a section tag is not UTF-8"))?;
            let version = r.u16()?;
            let len = r.u64()?;
            if len > r.remaining() as u64 {
                return Err(r.error(&format!("section {tag} claims {len} bytes")));
            }
            let payload = r.take(len as usize)?;
            let want = r.take(32)?;
            let got = sha256::digest(payload);
            if got[..] != want[..] {
                return Err(StateError(format!("section {tag}: its SHA-256 does not match its payload")));
            }
            if sections.iter().any(|s: &SectionRef| s.tag == tag) {
                return Err(StateError(format!("section {tag} appears twice")));
            }
            sections.push(SectionRef { tag, version, payload, sha256: sha256::hex(&got) });
        }
        r.finish()?;
        Ok(Parsed { format, sections })
    }

    pub fn get(&self, tag: &str) -> Option<&SectionRef<'a>> {
        self.sections.iter().find(|s| s.tag == tag)
    }

    /// The section `tag`, or a refusal naming it as missing.
    pub fn require(&self, tag: &str) -> Result<&SectionRef<'a>, StateError> {
        self.get(tag).ok_or_else(|| StateError(format!("the state has no section {tag}")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug, PartialEq, Default)]
    struct Inner {
        a: u32,
        b: Option<String>,
    }
    state_struct!(Inner { a, b });

    #[derive(Debug, PartialEq, Clone, Copy)]
    enum Mode {
        Off,
        On,
        Held,
    }
    state_enum!(Mode { Off, On, Held });

    #[derive(Debug)]
    struct Outer {
        n: u64,
        flag: bool,
        list: Vec<Inner>,
        queue: VecDeque<(u8, i64)>,
        map: HashMap<u64, Vec<u8>>,
        tree: BTreeMap<String, Mode>,
        set: HashSet<u16>,
        words: [u32; 3],
        rate: f64,
        host: Option<std::fs::File>,
    }
    impl PartialEq for Outer {
        fn eq(&self, o: &Self) -> bool {
            (self.n, self.flag, &self.list, &self.queue, &self.map, &self.tree, &self.set, self.words, self.rate)
                == (o.n, o.flag, &o.list, &o.queue, &o.map, &o.tree, &o.set, o.words, o.rate)
        }
    }
    state_struct!(Outer { n, flag, list, queue, map, tree, set, words, rate } skip { host = None });

    fn sample() -> Outer {
        let mut map = HashMap::new();
        for i in 0..50u64 {
            map.insert(i * 977 % 101, vec![i as u8; (i % 5) as usize]);
        }
        Outer {
            n: u64::MAX - 3,
            flag: true,
            list: vec![Inner { a: 7, b: None }, Inner { a: 9, b: Some("x\u{e9}".into()) }],
            queue: [(1, -5), (2, i64::MIN)].into_iter().collect(),
            map,
            tree: [("b".to_string(), Mode::Held), ("a".to_string(), Mode::Off)].into_iter().collect(),
            set: [5, 1, 9].into_iter().collect(),
            words: [1, 2, 3],
            rate: 0.1,
            host: None,
        }
    }

    /// A state reads back equal, and writes the same bytes again (a hash map in key order).
    #[test]
    fn a_struct_round_trips_byte_identically() {
        let s = sample();
        let mut w = Writer::new();
        s.put(&mut w);
        let a = w.into_bytes();
        let mut r = Reader::new(&a, "test");
        let back = Outer::get(&mut r).unwrap();
        r.finish().unwrap();
        assert_eq!(back, s);
        assert!(back.host.is_none(), "a skipped field is rebuilt, not read");
        let mut w = Writer::new();
        back.put(&mut w);
        assert_eq!(w.into_bytes(), a);
    }

    /// A short payload, a left-over byte, a bad flag and a bad variant are refused by name.
    #[test]
    fn damage_is_named() {
        let mut w = Writer::new();
        sample().put(&mut w);
        let a = w.into_bytes();
        let e = Outer::get(&mut Reader::new(&a[..a.len() - 1], "CPU_")).unwrap_err();
        assert!(e.0.starts_with("CPU_: ends early"), "{e}");
        let mut long = a.clone();
        long.push(0);
        let mut r = Reader::new(&long, "X");
        Outer::get(&mut r).unwrap();
        assert!(r.finish().unwrap_err().0.contains("1 byte(s) left unread"));
        assert!(Mode::get(&mut Reader::new(&[3], "M")).is_err());
        assert!(bool::get(&mut Reader::new(&[2], "B")).is_err());
    }

    /// A file of sections parses back with each payload checked; a flipped byte, an unknown
    /// version and a missing section are refused by name.
    #[test]
    fn a_file_of_sections() {
        let mut f = File::new();
        f.section("CPU_", 1, |w| w.u64(42)).unwrap();
        f.section("IOA:storage:1", 3, |w| w.str("unit")).unwrap();
        assert!(f.section("CPU_", 1, |_| {}).is_err());
        let bytes = f.to_bytes();
        assert_eq!(bytes.len() as u64, f.len());
        let p = Parsed::parse(&bytes).unwrap();
        assert_eq!(p.sections.len(), 2);
        let mut r = p.require("CPU_").unwrap().reader(&[1]).unwrap();
        assert_eq!(r.u64().unwrap(), 42);
        r.finish().unwrap();
        assert!(p.require("IOA:storage:1").unwrap().reader(&[1, 2]).err().unwrap().0.contains("version 3"));
        assert!(p.require("SP__").err().unwrap().0.contains("no section SP__"));
        let mut bad = bytes.clone();
        let at = bad.len() - 40;
        bad[at] ^= 0xFF;
        assert!(Parsed::parse(&bad).is_err());
        assert!(Parsed::parse(b"NOTSTATE").is_err());
    }
}
