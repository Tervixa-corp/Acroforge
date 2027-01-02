//! Core PDF object model (COS — "Carousel Object System").
//!
//! AcroForge implements ISO 32000 object semantics directly. Nothing here is
//! borrowed from another PDF implementation; the shapes follow the standard.

use std::collections::BTreeMap;
use std::fmt;

/// An indirect reference: object number and generation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Ref {
    pub num: u32,
    pub gen: u16,
}

impl Ref {
    pub fn new(num: u32, gen: u16) -> Self {
        Self { num, gen }
    }
}

impl fmt::Display for Ref {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {} R", self.num, self.gen)
    }
}

/// Private-use sentinel prefix marking a raw-byte-encoded PDF name inside a `String`.
///
/// Valid UTF-8 names that do not begin with this prefix stay verbatim so existing
/// ASCII/UTF-8 callers remain unchanged; non-UTF-8 byte sequences (and valid UTF-8
/// byte sequences that start with this prefix) are hex-encoded behind the prefix so
/// every distinct byte sequence maps to a distinct `String` and serialises back
/// byte-identically.
pub const RAW_NAME_PREFIX: &str = "\u{E000}\u{F8FF}";

/// Convert raw decoded PDF name bytes into a lossless `String`.
pub fn name_string_from_bytes(bytes: &[u8]) -> String {
    if let Ok(s) = std::str::from_utf8(bytes) {
        if !s.starts_with(RAW_NAME_PREFIX) {
            return s.to_string();
        }
    }
    let mut out = String::with_capacity(RAW_NAME_PREFIX.len() + bytes.len() * 2);
    out.push_str(RAW_NAME_PREFIX);
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0F) as usize] as char);
    }
    out
}

/// Recover the original PDF name bytes from a `String` produced by [`name_string_from_bytes`].
pub fn name_str_to_bytes(name: &str) -> std::borrow::Cow<'_, [u8]> {
    if let Some(hex) = name.strip_prefix(RAW_NAME_PREFIX) {
        let hb = hex.as_bytes();
        if hb.len() % 2 == 0 {
            let mut out = Vec::with_capacity(hb.len() / 2);
            let mut valid = true;
            for pair in hb.chunks_exact(2) {
                match (hex_nibble(pair[0]), hex_nibble(pair[1])) {
                    (Some(hi), Some(lo)) => out.push((hi << 4) | lo),
                    _ => {
                        valid = false;
                        break;
                    }
                }
            }
            if valid {
                return std::borrow::Cow::Owned(out);
            }
        }
    }
    std::borrow::Cow::Borrowed(name.as_bytes())
}

#[inline]
fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// A PDF name object. Stored decoded (`/A#20B` becomes `A B`); arbitrary raw
/// bytes are preserved losslessly via [`name_string_from_bytes`].
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Name(pub String);

impl Name {
    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn from_bytes(bytes: &[u8]) -> Self {
        Name(name_string_from_bytes(bytes))
    }

    pub fn to_bytes(&self) -> std::borrow::Cow<'_, [u8]> {
        name_str_to_bytes(&self.0)
    }
}

impl From<&str> for Name {
    fn from(s: &str) -> Self {
        Name(s.to_string())
    }
}

impl fmt::Display for Name {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// A dictionary. Ordered so that serialisation is deterministic.
pub type Dict = BTreeMap<String, Object>;

/// A stream object: a dictionary plus the raw (still encoded) bytes.
#[derive(Clone, Debug, PartialEq)]
pub struct Stream {
    pub dict: Dict,
    pub raw: Vec<u8>,
    /// For inline images the data is delimited rather than length-prefixed.
    pub inline: bool,
}

impl Stream {
    pub fn new(dict: Dict, raw: Vec<u8>) -> Self {
        Self {
            dict,
            raw,
            inline: false,
        }
    }
}

/// A PDF object.
#[derive(Clone, Debug, PartialEq)]
pub enum Object {
    Null,
    Bool(bool),
    Int(i64),
    Real(f64),
    Str(Vec<u8>),
    Name(Name),
    Array(Vec<Object>),
    Dict(Dict),
    Stream(Stream),
    Ref(Ref),
}

impl Default for Object {
    fn default() -> Self {
        Object::Null
    }
}

impl Object {
    pub fn name(s: &str) -> Object {
        Object::Name(Name(s.to_string()))
    }

    pub fn dict(pairs: impl IntoIterator<Item = (&'static str, Object)>) -> Object {
        let mut d = Dict::new();
        for (k, v) in pairs {
            d.insert(k.to_string(), v);
        }
        Object::Dict(d)
    }

    pub fn as_dict(&self) -> Option<&Dict> {
        match self {
            Object::Dict(d) => Some(d),
            Object::Stream(s) => Some(&s.dict),
            _ => None,
        }
    }

    pub fn as_array(&self) -> Option<&[Object]> {
        match self {
            Object::Array(a) => Some(a),
            _ => None,
        }
    }

    pub fn as_name(&self) -> Option<&str> {
        match self {
            Object::Name(n) => Some(n.as_str()),
            _ => None,
        }
    }

    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Object::Int(i) => Some(*i),
            Object::Real(r) => Some(*r as i64),
            _ => None,
        }
    }

    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Object::Int(i) => Some(*i as f64),
            Object::Real(r) => Some(*r),
            _ => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Object::Bool(b) => Some(*b),
            _ => None,
        }
    }

    pub fn as_str_bytes(&self) -> Option<&[u8]> {
        match self {
            Object::Str(s) => Some(s),
            _ => None,
        }
    }

    pub fn is_null(&self) -> bool {
        matches!(self, Object::Null)
    }

    /// Dictionary lookup by key.
    pub fn get(&self, key: &str) -> Option<&Object> {
        self.as_dict().and_then(|d| d.get(key))
    }

    pub fn type_name(&self) -> &'static str {
        match self {
            Object::Null => "null",
            Object::Bool(_) => "boolean",
            Object::Int(_) => "integer",
            Object::Real(_) => "real",
            Object::Str(_) => "string",
            Object::Name(_) => "name",
            Object::Array(_) => "array",
            Object::Dict(_) => "dictionary",
            Object::Stream(_) => "stream",
            Object::Ref(_) => "reference",
        }
    }
}

impl From<i64> for Object {
    fn from(v: i64) -> Self {
        Object::Int(v)
    }
}

impl From<f64> for Object {
    fn from(v: f64) -> Self {
        Object::Real(v)
    }
}

impl From<&str> for Object {
    fn from(v: &str) -> Self {
        Object::Name(Name(v.to_string()))
    }
}

impl From<Vec<Object>> for Object {
    fn from(v: Vec<Object>) -> Self {
        Object::Array(v)
    }
}

impl From<Dict> for Object {
    fn from(v: Dict) -> Self {
        Object::Dict(v)
    }
}

impl From<Ref> for Object {
    fn from(v: Ref) -> Self {
        Object::Ref(v)
    }
}

/// Number formatting that round-trips cleanly through a PDF file.
pub fn format_number(v: f64) -> String {
    if !v.is_finite() || v == 0.0 {
        return "0".into();
    }
    if v.fract() == 0.0 && v.abs() < 1e15 {
        format!("{}", v as i64)
    } else {
        // Rust's Display for f64 produces an exponent-free decimal that preserves
        // the exact float value without rounding small reals like 1e-7 to zero.
        format!("{v}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_number_preserves_small_reals_without_exponents() {
        assert_eq!(format_number(0.0000001), "0.0000001");
        assert_eq!(format_number(-0.0000001), "-0.0000001");
        assert_eq!(format_number(1e-12), "0.000000000001");
        assert!(!format_number(1e-12).contains(['e', 'E']));
        assert_eq!(format_number(-0.0), "0");
        assert_eq!(format_number(f64::NAN), "0");
        assert_eq!(format_number(42.0), "42");
        assert_eq!(format_number(1.5), "1.5");
    }

    #[test]
    fn raw_name_encoding_is_lossless_and_injective() {
        let a = name_string_from_bytes(&[b'F', 0xE9]);
        let b = name_string_from_bytes(&[b'F', 0xEA]);
        assert_ne!(a, b);
        assert_eq!(&*name_str_to_bytes(&a), &[b'F', 0xE9]);
        assert_eq!(&*name_str_to_bytes(&b), &[b'F', 0xEA]);

        let literal_prefix = format!("{RAW_NAME_PREFIX}46E9");
        let encoded_literal = name_string_from_bytes(literal_prefix.as_bytes());
        assert_ne!(encoded_literal, a);
        assert_eq!(&*name_str_to_bytes(&encoded_literal), literal_prefix.as_bytes());
    }
}
