//! Serialisation and the incremental save model.
//!
//! AcroForge never rewrites an opened file in place. A save appends a new
//! revision: changed objects, a cross-reference section covering exactly those
//! objects, and a trailer whose `/Prev` points at the previous revision. The
//! original bytes stay byte-identical, so an interrupted save cannot destroy
//! the document and the previous revision remains readable.

use std::collections::BTreeMap;

use crate::error::Result;
use crate::object::{format_number, Object, Ref, Stream};

/// Serialise any object to PDF syntax.
pub fn write_object(obj: &Object, out: &mut Vec<u8>) {
    match obj {
        Object::Null => out.extend_from_slice(b"null"),
        Object::Bool(true) => out.extend_from_slice(b"true"),
        Object::Bool(false) => out.extend_from_slice(b"false"),
        Object::Int(i) => out.extend_from_slice(i.to_string().as_bytes()),
        Object::Real(r) => out.extend_from_slice(format_number(*r).as_bytes()),
        Object::Str(bytes) => write_string(bytes, out),
        Object::Name(n) => write_name(n.as_str(), out),
        Object::Array(items) => {
            out.push(b'[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(b' ');
                }
                write_object(item, out);
            }
            out.push(b']');
        }
        Object::Dict(dict) => write_dict(dict, out),
        Object::Stream(stream) => {
            write_stream(stream, out);
        }
        Object::Ref(r) => out.extend_from_slice(format!("{} {} R", r.num, r.gen).as_bytes()),
    }
}

fn write_dict(dict: &crate::object::Dict, out: &mut Vec<u8>) {
    out.extend_from_slice(b"<<");
    for (k, v) in dict {
        write_name(k, out);
        out.push(b' ');
        write_object(v, out);
        out.push(b' ');
    }
    out.extend_from_slice(b">>");
}

fn write_stream(stream: &Stream, out: &mut Vec<u8>) {
    let mut dict = stream.dict.clone();
    dict.insert("Length".into(), Object::Int(stream.raw.len() as i64));
    write_dict(&dict, out);
    out.extend_from_slice(b"\nstream\n");
    out.extend_from_slice(&stream.raw);
    out.extend_from_slice(b"\nendstream");
}

fn write_string(bytes: &[u8], out: &mut Vec<u8>) {
    // Prefer a hex string: unambiguous for arbitrary binary data.
    out.push(b'<');
    for b in bytes {
        out.extend_from_slice(format!("{b:02X}").as_bytes());
    }
    out.push(b'>');
}

fn write_name(name: &str, out: &mut Vec<u8>) {
    out.push(b'/');
    for &b in name.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'+' | b'*' | b'$' | b'@') {
            out.push(b);
        } else {
            out.extend_from_slice(format!("#{b:02X}").as_bytes());
        }
    }
}

/// Locate the `startxref` value of an existing file.
pub fn find_startxref(data: &[u8]) -> Option<u64> {
    let needle = b"startxref";
    let window_start = data.len().saturating_sub(8192);
    let window = &data[window_start..];
    let idx = window.windows(needle.len()).rposition(|w| w == needle)?;
    let mut i = window_start + idx + needle.len();
    while i < data.len() && matches!(data[i], b' ' | b'\r' | b'\n' | b'\t') {
        i += 1;
    }
    let start = i;
    while i < data.len() && data[i].is_ascii_digit() {
        i += 1;
    }
    std::str::from_utf8(&data[start..i]).ok()?.parse().ok()
}

/// Builds one incremental revision on top of an existing document.
pub struct IncrementalWriter<'a> {
    base: &'a [u8],
    /// Objects to write, keyed by object number.
    pub changed: BTreeMap<u32, Object>,
    /// Trailer keys to carry over, such as `/Root` and `/Info`.
    pub trailer: crate::object::Dict,
    /// Objects freed (deleted) in this revision.
    pub freed: Vec<u32>,
    /// Highest object number in use.
    pub size: u32,
}

impl<'a> IncrementalWriter<'a> {
    pub fn new(base: &'a [u8], trailer: &crate::object::Dict, size: u32) -> Self {
        let mut t = crate::object::Dict::new();
        for key in ["Root", "Info", "ID"] {
            if let Some(v) = trailer.get(key) {
                t.insert(key.to_string(), v.clone());
            }
        }
        Self {
            base,
            changed: BTreeMap::new(),
            trailer: t,
            freed: Vec::new(),
            size,
        }
    }

    pub fn put(&mut self, num: u32, obj: Object) {
        self.changed.insert(num, obj);
        if num + 1 > self.size {
            self.size = num + 1;
        }
    }

    /// Serialise `obj` into a new object number and return its reference.
    pub fn allocate(&mut self, obj: Object) -> Ref {
        let num = self.size;
        self.size += 1;
        self.changed.insert(num, obj);
        Ref::new(num, 0)
    }

    pub fn free(&mut self, num: u32) {
        self.freed.push(num);
    }

    /// Produce the complete new file bytes.
    pub fn finish(&self) -> Result<Vec<u8>> {
        let prev_startxref = find_startxref(self.base).unwrap_or(0);
        let mut out = Vec::with_capacity(self.base.len() + 64 * 1024);
        out.extend_from_slice(self.base);
        // A trailing newline keeps the previous token stream well-formed.
        if !out.ends_with(b"\n") {
            out.push(b'\n');
        }

        let mut offsets: BTreeMap<u32, u64> = BTreeMap::new();
        for (num, obj) in &self.changed {
            offsets.insert(*num, out.len() as u64);
            out.extend_from_slice(format!("{num} 0 obj\n").as_bytes());
            write_object(obj, &mut out);
            out.extend_from_slice(b"\nendobj\n");
        }

        let xref_pos = out.len() as u64;
        // Group free and in-use entries into contiguous subsections.
        let mut sections: BTreeMap<u32, Vec<(u32, Option<u64>)>> = BTreeMap::new();
        for num in &self.freed {
            sections.entry(*num).or_default().push((*num, None));
        }
        for (num, off) in &offsets {
            sections.entry(*num).or_default().push((*num, Some(*off)));
        }

        out.extend_from_slice(b"xref\n");
        for (start, entries) in &sections {
            out.extend_from_slice(format!("{} {}\n", start, entries.len()).as_bytes());
            for (_, off) in entries {
                match off {
                    Some(o) => out.extend_from_slice(format!("{o:010} 00000 n \n").as_bytes()),
                    None => out.extend_from_slice(b"0000000000 00001 f \n"),
                }
            }
        }

        let mut trailer = self.trailer.clone();
        trailer.insert("Size".into(), Object::Int(self.size as i64));
        trailer.insert("Prev".into(), Object::Int(prev_startxref as i64));
        out.extend_from_slice(b"trailer\n");
        write_object(&Object::Dict(trailer), &mut out);
        out.extend_from_slice(
            format!("\nstartxref\n{xref_pos}\n%%EOF\n").as_bytes(),
        );
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::object::Dict;

    #[test]
    fn round_trips_objects() {
        let obj = Object::dict([
            ("Type", Object::name("Test")),
            ("Num", Object::Int(42)),
            ("Real", Object::Real(1.5)),
            ("Arr", Object::Array(vec![Object::Int(1), Object::Bool(true)])),
            ("Str", Object::Str(b"hi".to_vec())),
            ("Ref", Object::Ref(Ref::new(7, 0))),
        ]);
        let mut buf = Vec::new();
        write_object(&obj, &mut buf);
        let text = String::from_utf8(buf).unwrap();
        assert!(text.contains("/Type /Test"));
        assert!(text.contains("/Num 42"));
        assert!(text.contains("/Ref 7 0 R"));
        assert!(text.contains("<6869>"));
    }

    #[test]
    fn names_are_escaped() {
        let mut buf = Vec::new();
        write_name("A B", &mut buf);
        assert_eq!(buf, b"/A#20B");
    }

    #[test]
    fn incremental_append_preserves_original() {
        let original = crate::parser::tests::minimal_pdf();
        let mut trailer = Dict::new();
        trailer.insert("Root".into(), Object::Ref(Ref::new(1, 0)));
        let mut w = IncrementalWriter::new(&original, &trailer, 6);
        w.put(5, Object::dict([("Type", Object::name("Font"))]));
        let out = w.finish().unwrap();
        assert!(out.starts_with(&original), "original bytes must be untouched");
        // The new revision must still parse.
        let doc = crate::parser::Document::from_bytes(out).unwrap();
        assert_eq!(doc.object_count(), 5);
        assert!(doc.catalog_ref().is_some());
    }
}
