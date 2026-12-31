//! Building a complete PDF file from objects.
//!
//! [`PdfBuilder`] is the opposite of [`crate::parser::Document`]: it collects
//! objects and serialises them with a fresh cross-reference table. Page-level
//! operations (merge, split, delete, reorder) use it to write a new document
//! whose object graph is consistent, instead of trying to patch a page tree in
//! place.
//!
//! [`PdfBuilder::finish_encrypted`] additionally applies a
//! [`SecurityHandler`](crate::security::SecurityHandler) to every string and
//! stream, which is how AcroForge writes password-protected files.

use std::collections::{BTreeMap, HashSet};

use crate::error::Result;
use crate::object::{Dict, Object, Ref, Stream};
use crate::security::SecurityHandler;
use crate::writer::write_object;

/// A document under construction.
#[derive(Clone, Debug)]
pub struct PdfBuilder {
    pub objects: BTreeMap<u32, Object>,
    next: u32,
    pub root: Option<Ref>,
    pub info: Option<Ref>,
    /// First element of the trailer `/ID` array.
    pub id0: Vec<u8>,
    /// Second element of the trailer `/ID` array.
    pub id1: Vec<u8>,
}

impl Default for PdfBuilder {
    fn default() -> Self {
        Self::new()
    }
}

impl PdfBuilder {
    pub fn new() -> Self {
        PdfBuilder {
            objects: BTreeMap::new(),
            next: 1,
            root: None,
            info: None,
            id0: Vec::new(),
            id1: Vec::new(),
        }
    }

    /// Store an object under a freshly allocated number.
    pub fn add(&mut self, obj: Object) -> Ref {
        let num = self.next;
        self.next += 1;
        self.objects.insert(num, obj);
        Ref::new(num, 0)
    }

    /// Store an object under a known number, growing `next` if needed.
    pub fn insert(&mut self, r: Ref, obj: Object) {
        self.objects.insert(r.num, obj);
        if r.num >= self.next {
            self.next = r.num + 1;
        }
    }

    pub fn get(&self, r: Ref) -> Option<Object> {
        self.objects.get(&r.num).cloned()
    }

    /// Replace the body of an existing object.
    pub fn set(&mut self, r: Ref, obj: Object) {
        self.objects.insert(r.num, obj);
    }

    /// Add a stream object with a plain (unencoded) body.
    pub fn add_stream(&mut self, dict: Dict, data: Vec<u8>) -> Ref {
        let mut d = dict;
        d.insert("Length".into(), Object::Int(data.len() as i64));
        self.add(Object::Stream(Stream::new(d, data)))
    }

    /// Object number that will be used by the next [`Self::add`].
    pub fn next_number(&self) -> u32 {
        self.next
    }

    /// Serialise the document with a classic cross-reference table.
    pub fn finish(&self) -> Result<Vec<u8>> {
        self.write(None)
    }

    /// Serialise the document, encrypting every string and stream.
    pub fn finish_encrypted(&self, security: &SecurityHandler) -> Result<Vec<u8>> {
        self.write(Some(security))
    }

    fn write(&self, security: Option<&SecurityHandler>) -> Result<Vec<u8>> {
        let mut out = Vec::with_capacity(256 * 1024);
        out.extend_from_slice(b"%PDF-1.7\n");
        out.extend_from_slice(b"%\xE2\xE3\xCF\xD3\n");

        // Reserve one object number for /Encrypt when encrypting: it must not be
        // encrypted itself, and its number must be known while encrypting.
        let encrypt_num = security.map(|_| self.next);
        let size = self.next + u32::from(encrypt_num.is_some());

        let mut offsets: BTreeMap<u32, u64> = BTreeMap::new();
        for (num, obj) in &self.objects {
            let body = match security {
                Some(sec) => encrypt_object(obj, sec, *num)?,
                None => obj.clone(),
            };
            offsets.insert(*num, out.len() as u64);
            out.extend_from_slice(format!("{num} 0 obj\n").as_bytes());
            write_object(&body, &mut out);
            out.extend_from_slice(b"\nendobj\n");
        }

        if let (Some(sec), Some(num)) = (security, encrypt_num) {
            offsets.insert(num, out.len() as u64);
            out.extend_from_slice(format!("{num} 0 obj\n").as_bytes());
            write_object(&Object::Dict(sec.encrypt_dict()), &mut out);
            out.extend_from_slice(b"\nendobj\n");
        }

        let xref_pos = out.len() as u64;
        out.extend_from_slice(format!("xref\n0 {size}\n").as_bytes());
        for num in 0..size {
            match offsets.get(&num) {
                Some(off) => out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes()),
                None => out.extend_from_slice(b"0000000000 65535 f \n"),
            }
        }

        let mut trailer = Dict::new();
        trailer.insert("Size".into(), Object::Int(size as i64));
        if let Some(r) = self.root {
            trailer.insert("Root".into(), Object::Ref(r));
        }
        if let Some(info) = self.info {
            trailer.insert("Info".into(), Object::Ref(info));
        }
        if let Some(num) = encrypt_num {
            trailer.insert("Encrypt".into(), Object::Ref(Ref::new(num, 0)));
            trailer.insert("ID".into(), Object::Array(self.id_array()));
        } else if !self.id0.is_empty() {
            trailer.insert("ID".into(), Object::Array(self.id_array()));
        }
        out.extend_from_slice(b"trailer\n");
        write_object(&Object::Dict(trailer), &mut out);
        out.extend_from_slice(format!("\nstartxref\n{xref_pos}\n%%EOF\n").as_bytes());
        Ok(out)
    }

    fn id_array(&self) -> Vec<Object> {
        vec![
            Object::Str(self.id0.clone()),
            Object::Str(self.id1.clone()),
        ]
    }
}

/// Copy every string and stream in `obj` through the cipher for its object number.
fn encrypt_object(obj: &Object, sec: &SecurityHandler, num: u32) -> Result<Object> {
    Ok(match obj {
        Object::Str(bytes) => Object::Str(sec.encrypt(num, 0, bytes)?),
        Object::Array(items) => Object::Array(
            items
                .iter()
                .map(|i| encrypt_object(i, sec, num))
                .collect::<Result<Vec<_>>>()?,
        ),
        Object::Dict(d) => Object::Dict(
            d.iter()
                .map(|(k, v)| Ok((k.clone(), encrypt_object(v, sec, num)?)))
                .collect::<Result<Dict>>()?,
        ),
        Object::Stream(s) => {
            // Metadata can be excluded from encryption.
            let is_metadata = s
                .dict
                .get("Type")
                .and_then(|o| o.as_name())
                .map(|n| n == "Metadata")
                .unwrap_or(false);
            let mut dict = s
                .dict
                .iter()
                .map(|(k, v)| Ok((k.clone(), encrypt_object(v, sec, num)?)))
                .collect::<Result<Dict>>()?;
            let raw = if is_metadata && !sec.encrypt_metadata {
                s.raw.clone()
            } else {
                sec.encrypt(num, 0, &s.raw)?
            };
            dict.insert("Length".into(), Object::Int(raw.len() as i64));
            Object::Stream(Stream::new(dict, raw))
        }
        other => other.clone(),
    })
}

/// Deep-copy an object from `src` into `dst`, remapping indirect references.
///
/// Cycles are handled by registering the destination reference before the
/// object body is imported. `skip` lists ob jects that must not be followed.
pub fn import_object(
    dst: &mut PdfBuilder,
    src: &crate::parser::Document,
    obj: &Object,
    map: &mut std::collections::HashMap<Ref, Ref>,
) -> Result<Object> {
    Ok(match obj {
        Object::Ref(r) => {
            if let Some(mapped) = map.get(r) {
                return Ok(Object::Ref(*mapped));
            }
            let num = dst.next_number();
            let placeholder = Ref::new(num, 0);
            map.insert(*r, placeholder);
            // Reserve the slot so a cycle resolves to `placeholder`.
            dst.insert(placeholder, Object::Null);
            let target = src.get_ref(*r)?;
            let imported = import_object(dst, src, &target, map)?;
            dst.set(placeholder, imported);
            Object::Ref(placeholder)
        }
        Object::Array(items) => Object::Array(
            items
                .iter()
                .map(|i| import_object(dst, src, i, map))
                .collect::<Result<Vec<_>>>()?,
        ),
        Object::Dict(d) => Object::Dict(
            d.iter()
                .map(|(k, v)| Ok((k.clone(), import_object(dst, src, v, map)?)))
                .collect::<Result<Dict>>()?,
        ),
        Object::Stream(s) => {
            let dict = s
                .dict
                .iter()
                .map(|(k, v)| Ok((k.clone(), import_object(dst, src, v, map)?)))
                .collect::<Result<Dict>>()?;
            Object::Stream(Stream::new(dict, s.raw.clone()))
        }
        other => other.clone(),
    })
}

/// Collect the set of object numbers reachable from `root`.
pub fn reachable(doc: &crate::parser::Document, roots: &[Ref]) -> HashSet<u32> {
    let mut seen = HashSet::new();
    let mut stack: Vec<Ref> = roots.to_vec();
    while let Some(r) = stack.pop() {
        if !seen.insert(r.num) {
            continue;
        }
        let Ok(obj) = doc.get_ref(r) else { continue };
        visit_refs(&obj, &mut |nested| stack.push(nested));
    }
    seen
}

fn visit_refs(obj: &Object, f: &mut impl FnMut(Ref)) {
    match obj {
        Object::Ref(r) => f(*r),
        Object::Array(a) => a.iter().for_each(|o| visit_refs(o, f)),
        Object::Dict(d) => d.values().for_each(|o| visit_refs(o, f)),
        Object::Stream(s) => s.dict.values().for_each(|o| visit_refs(o, f)),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::tests::minimal_pdf;

    #[test]
    fn rebuilds_a_document() {
        let doc = crate::parser::Document::from_bytes(minimal_pdf()).unwrap();
        let mut b = PdfBuilder::new();
        let mut map = std::collections::HashMap::new();
        let root = import_object(
            &mut b,
            &doc,
            &Object::Ref(doc.catalog_ref().unwrap()),
            &mut map,
        )
        .unwrap();
        b.root = root.as_array().map(|_| None).unwrap_or_else(|| match root {
            Object::Ref(r) => Some(r),
            _ => None,
        });
        let bytes = b.finish().unwrap();
        let again = crate::parser::Document::from_bytes(bytes).unwrap();
        assert!(again.catalog_ref().is_some());
        assert!(again.object_count() >= 2);
    }

    #[test]
    fn encrypted_round_trip() {
        let mut b = PdfBuilder::new();
        let pages = b.add(Object::dict([
            ("Type", Object::name("Pages")),
            ("Kids", Object::Array(vec![])),
            ("Count", Object::Int(0)),
        ]));
        let root = b.add(Object::dict([
            ("Type", Object::name("Catalog")),
            ("Pages", Object::Ref(pages)),
        ]));
        b.root = Some(root);
        b.id0 = b"0123456789abcdef".to_vec();
        b.id1 = b"0123456789abcdef".to_vec();

        let sec = SecurityHandler::new_aes128("open-sesame", "owner", 0xFFFF_FFFC, &b.id0);
        let bytes = b.finish_encrypted(&sec).unwrap();

        // Without the password the file must refuse to open.
        assert!(crate::parser::Document::from_bytes(bytes.clone()).is_err());
        let doc = crate::parser::Document::from_bytes_with_password(bytes, b"open-sesame").unwrap();
        assert!(doc.catalog_ref().is_some());
    }
}
