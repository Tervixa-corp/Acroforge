//! Serialisation and the incremental save model.
//!
//! AcroForge never rewrites an opened file in place. A save appends a new
//! revision: changed objects, a cross-reference section covering exactly those
//! objects, and a trailer whose `/Prev` points at the previous revision. The
//! original bytes stay byte-identical, so an interrupted save cannot destroy
//! the document and the previous revision remains readable.

use std::collections::BTreeMap;

use crate::error::{Error, Result};
use crate::object::{format_number, name_str_to_bytes, Object, Ref, Stream};
use crate::parser::{read_xref_summary, XrefEntry};
use crate::security::SecurityHandler;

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
    let bytes = name_str_to_bytes(name);
    for &b in bytes.as_ref() {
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
    /// Optional explicit generation overrides for replacement objects.
    generations: BTreeMap<u32, u16>,
    /// Preserved `/Encrypt` trailer entry, if present in the base trailer.
    encrypt_entry: Option<Object>,
    /// Optional active security handler used to encrypt replacement objects.
    security: Option<SecurityHandler>,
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
            generations: BTreeMap::new(),
            encrypt_entry: trailer.get("Encrypt").cloned(),
            security: None,
        }
    }

    /// Attach the active [`SecurityHandler`] so replacement objects written to
    /// an encrypted document are encrypted and `/Encrypt` is preserved.
    pub fn with_security(mut self, sec: SecurityHandler) -> Self {
        self.security = Some(sec);
        self
    }

    /// Attach the active [`SecurityHandler`] in place.
    pub fn set_security(&mut self, sec: SecurityHandler) {
        self.security = Some(sec);
    }

    /// Override the generation number emitted for object `num`.
    pub fn set_generation(&mut self, num: u32, gen: u16) {
        self.generations.insert(num, gen);
    }

    /// Replace an existing indirect object while preserving its generation.
    pub fn put_ref(&mut self, r: Ref, obj: Object) {
        self.generations.insert(r.num, r.gen);
        self.put(r.num, obj);
    }

    pub fn put(&mut self, num: u32, obj: Object) {
        self.freed.retain(|&n| n != num);
        self.changed.insert(num, obj);
        if num + 1 > self.size {
            self.size = num + 1;
        }
    }

    /// Serialise `obj` into a new object number and return its reference.
    pub fn allocate(&mut self, obj: Object) -> Ref {
        let num = self.size;
        self.size += 1;
        self.freed.retain(|&n| n != num);
        self.generations.insert(num, 0);
        self.changed.insert(num, obj);
        Ref::new(num, 0)
    }

    pub fn free(&mut self, num: u32) {
        self.changed.remove(&num);
        self.generations.remove(&num);
        if !self.freed.contains(&num) {
            self.freed.push(num);
        }
    }

    /// Produce the complete new file bytes.
    pub fn finish(&self) -> Result<Vec<u8>> {
        let Some(prev_startxref) = find_startxref(self.base) else {
            return Err(Error::Unsupported(
                "cannot incrementally save PDF without startxref; rebuild required".into(),
            ));
        };
        if prev_startxref as usize >= self.base.len() {
            return Err(Error::Unsupported(
                "cannot incrementally save PDF with out-of-range startxref; rebuild required".into(),
            ));
        }
        let Some((base_xref, base_trailer)) = read_xref_summary(self.base) else {
            return Err(Error::Unsupported(
                "cannot incrementally save PDF with unreadable cross-reference section; rebuild required".into(),
            ));
        };

        let encrypt_entry = self
            .encrypt_entry
            .clone()
            .or_else(|| base_trailer.get("Encrypt").cloned());
        if encrypt_entry.is_some() && self.security.is_none() {
            return Err(Error::Unsupported(
                "cannot incrementally save encrypted document without active security handler".into(),
            ));
        }
        if encrypt_entry.is_none() && self.security.is_some() {
            return Err(Error::Unsupported(
                "cannot attach security handler via incremental save; rebuild required".into(),
            ));
        }
        let encrypt_num = encrypt_entry.as_ref().and_then(|o| match o {
            Object::Ref(r) => Some(r.num),
            _ => None,
        });

        let mut out = Vec::with_capacity(self.base.len() + 64 * 1024);
        out.extend_from_slice(self.base);
        // A trailing newline keeps the previous token stream well-formed.
        if !out.ends_with(b"\n") {
            out.push(b'\n');
        }

        // Maintain strictly one final state per object number (replacement wins
        // if caller mutated `pub changed` and `pub freed` directly).
        let mut entries: BTreeMap<u32, Option<(u64, u16)>> = BTreeMap::new();
        for &num in &self.freed {
            entries.insert(num, None);
        }

        for (num, obj) in &self.changed {
            let gen = self
                .generations
                .get(num)
                .copied()
                .or_else(|| match base_xref.get(num) {
                    Some(XrefEntry::InFile { gen, .. }) => Some(*gen),
                    _ => None,
                })
                .unwrap_or(0);
            let body = match (&self.security, Some(*num) != encrypt_num) {
                (Some(sec), true) => crate::build::encrypt_object(obj, sec, *num, gen)?,
                _ => obj.clone(),
            };
            entries.insert(*num, Some((out.len() as u64, gen)));
            out.extend_from_slice(format!("{num} {gen} obj\n").as_bytes());
            write_object(&body, &mut out);
            out.extend_from_slice(b"\nendobj\n");
        }

        let xref_pos = out.len() as u64;
        out.extend_from_slice(b"xref\n");
        // Group contiguous object numbers into well-formed xref subsections.
        let mut iter = entries.into_iter().peekable();
        while let Some((start, first_val)) = iter.next() {
            let mut run = vec![(start, first_val)];
            let mut expected = start.checked_add(1);
            while let (Some(exp), Some(&(next_num, _))) = (expected, iter.peek()) {
                if next_num == exp {
                    run.push(iter.next().unwrap());
                    expected = exp.checked_add(1);
                } else {
                    break;
                }
            }
            out.extend_from_slice(format!("{} {}\n", start, run.len()).as_bytes());
            for (num, val) in run {
                match val {
                    Some((o, gen)) => {
                        out.extend_from_slice(format!("{o:010} {gen:05} n \n").as_bytes());
                    }
                    None => {
                        let free_gen = match base_xref.get(&num) {
                            Some(XrefEntry::InFile { gen, .. }) => gen.saturating_add(1),
                            _ => 1,
                        };
                        out.extend_from_slice(format!("0000000000 {free_gen:05} f \n").as_bytes());
                    }
                }
            }
        }

        let mut trailer = self.trailer.clone();
        if let Some(enc) = encrypt_entry {
            trailer.insert("Encrypt".into(), enc);
        }
        if !trailer.contains_key("ID") {
            if let Some(id) = base_trailer.get("ID") {
                trailer.insert("ID".into(), id.clone());
            }
        }
        trailer.insert("Size".into(), Object::Int(self.size as i64));
        trailer.insert("Prev".into(), Object::Int(prev_startxref as i64));
        out.extend_from_slice(b"trailer\n");
        write_object(&Object::Dict(trailer), &mut out);
        out.extend_from_slice(format!("\nstartxref\n{xref_pos}\n%%EOF\n").as_bytes());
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

    #[test]
    fn write_name_emits_original_non_utf8_bytes() {
        let name = crate::object::name_string_from_bytes(&[b'F', 0xE9]);
        let mut buf = Vec::new();
        write_name(&name, &mut buf);
        assert_eq!(buf, b"/F#E9");
        let name2 = crate::object::name_string_from_bytes(&[b'F', 0xEA]);
        buf.clear();
        write_name(&name2, &mut buf);
        assert_eq!(buf, b"/F#EA");
    }

    #[test]
    fn incremental_writer_rejects_missing_startxref() {
        let original = crate::parser::tests::minimal_pdf();
        let cut = original
            .windows(4)
            .position(|w| w == b"xref")
            .unwrap();
        let repaired = &original[..cut];
        let mut trailer = Dict::new();
        trailer.insert("Root".into(), Object::Ref(Ref::new(1, 0)));
        let mut w = IncrementalWriter::new(repaired, &trailer, 6);
        w.put(5, Object::dict([("Type", Object::name("Font"))]));
        assert!(matches!(w.finish(), Err(Error::Unsupported(_))));
    }

    #[test]
    fn incremental_writer_preserves_existing_generation() {
        let mut pdf = Vec::new();
        pdf.extend_from_slice(b"%PDF-1.7\n");
        let off1 = pdf.len();
        pdf.extend_from_slice(b"1 0 obj\n<< /Type /Catalog /Info 2 1 R >>\nendobj\n");
        let off2 = pdf.len();
        pdf.extend_from_slice(b"2 1 obj\n<< /Title (Old) >>\nendobj\n");
        let xref_pos = pdf.len();
        pdf.extend_from_slice(
            format!(
                "xref\n0 3\n0000000000 65535 f \n{off1:010} 00000 n \n{off2:010} 00001 n \ntrailer\n<< /Size 3 /Root 1 0 R /Info 2 1 R >>\nstartxref\n{xref_pos}\n%%EOF\n"
            )
            .as_bytes(),
        );
        let doc = crate::parser::Document::from_bytes(pdf.clone()).unwrap();
        let mut w = IncrementalWriter::new(doc.raw_bytes(), doc.trailer(), 3);
        w.put(2, Object::dict([("Title", Object::Str(b"New".to_vec()))]));
        let out = w.finish().unwrap();
        let text = String::from_utf8_lossy(&out);
        assert!(text.contains("2 1 obj\n"), "replacement header must keep gen 1");
        assert!(text.contains("00001 n \n"), "xref entry must keep gen 1");
        let reopened = crate::parser::Document::from_bytes(out).unwrap();
        assert_eq!(
            reopened.get_ref(Ref::new(2, 1)).unwrap().get("Title"),
            Some(&Object::Str(b"New".to_vec()))
        );
        assert_eq!(reopened.get_ref(Ref::new(2, 0)).unwrap(), Object::Null);
    }

    #[test]
    fn incremental_writer_encrypts_or_rejects_encrypted_documents() {
        let mut b = crate::build::PdfBuilder::new();
        let root = b.add(Object::dict([("Type", Object::name("Catalog"))]));
        let info = b.add(Object::dict([("Title", Object::Str(b"Old".to_vec()))]));
        b.root = Some(root);
        b.info = Some(info);
        b.id0 = b"0123456789abcdef".to_vec();
        b.id1 = b"0123456789abcdef".to_vec();
        let sec = SecurityHandler::new_aes256(
            "pw",
            "owner",
            crate::security::permissions::ALL,
            &b.id0,
        );
        let enc_pdf = b.finish_encrypted(&sec).unwrap();
        let doc = crate::parser::Document::from_bytes_with_password(enc_pdf, b"pw").unwrap();

        // Without security handler, incremental save must refuse rather than leak plaintext.
        let mut w_no_sec = IncrementalWriter::new(doc.raw_bytes(), doc.trailer(), 4);
        w_no_sec.put(info.num, Object::dict([("Title", Object::Str(b"SecretNew".to_vec()))]));
        assert!(matches!(w_no_sec.finish(), Err(Error::Unsupported(_))));

        // With active security handler, replacement must be encrypted and reopen cleanly.
        let mut w = IncrementalWriter::new(doc.raw_bytes(), doc.trailer(), 4)
            .with_security(doc.security().unwrap().clone());
        w.put(info.num, Object::dict([("Title", Object::Str(b"SecretNew".to_vec()))]));
        let out = w.finish().unwrap();
        let raw_hex = b"5365637265744E6577"; // "SecretNew"
        assert!(!out.windows(raw_hex.len()).any(|w| w == raw_hex));
        let reopened = crate::parser::Document::from_bytes_with_password(out, b"pw").unwrap();
        assert_eq!(
            reopened.get_ref(info).unwrap().get("Title"),
            Some(&Object::Str(b"SecretNew".to_vec()))
        );
    }

    #[test]
    fn incremental_writer_keeps_put_and_free_mutually_exclusive() {
        let original = crate::parser::tests::minimal_pdf();
        let mut trailer = Dict::new();
        trailer.insert("Root".into(), Object::Ref(Ref::new(1, 0)));
        let mut w = IncrementalWriter::new(&original, &trailer, 6);
        w.put(5, Object::dict([("Type", Object::name("Font"))]));
        w.free(5);
        let out = w.finish().unwrap();
        let text = String::from_utf8_lossy(&out);
        let xref_tail = text.rsplit("\nxref\n").next().unwrap();
        assert!(xref_tail.starts_with("5 1\n"), "got xref tail: {xref_tail}");
        assert!(xref_tail.contains("0000000000 00001 f \n"));

        // Later put removes free entry.
        let mut w2 = IncrementalWriter::new(&original, &trailer, 6);
        w2.free(5);
        w2.put(5, Object::dict([("Type", Object::name("Font"))]));
        let out2 = w2.finish().unwrap();
        let text2 = String::from_utf8_lossy(&out2);
        let xref_tail2 = text2.rsplit("\nxref\n").next().unwrap();
        assert!(xref_tail2.starts_with("5 1\n"), "got xref tail: {xref_tail2}");
        assert!(xref_tail2.contains("00000 n \n"));
    }
}
