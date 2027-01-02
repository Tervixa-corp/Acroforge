//! Hardened PDF repair, cross-reference validation, repair diagnostics, and
//! digital-signature rewrite protection.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use crate::build::PdfBuilder;
use crate::error::{Error, Result};
use crate::lexer::{is_regular, Lexer, Token};
use crate::object::{Dict, Object, Ref};
use crate::parser::{parse_indirect_at_in, Document, XrefEntry};
use crate::writer::find_startxref;

/// Maximum depth when walking `/AcroForm` `/Fields` / `/Kids` for signatures.
const MAX_SIG_WALK_DEPTH: usize = 32;
/// Maximum number of fields inspected when detecting signatures.
const MAX_SIG_WALK_NODES: usize = 10_000;

/// Options controlling [`repair_pdf_with_options`].
#[derive(Clone, Debug, Default)]
pub struct RepairOptions {
    /// Allow destructive full rewrite even when the document contains digital signatures.
    pub force: bool,
    /// Optional user or owner password for encrypted PDFs.
    pub password: Option<Vec<u8>>,
}

/// Summary produced by [`repair_pdf`] and [`repair_pdf_with_options`].
#[derive(Clone, Debug, Default)]
pub struct RepairReport {
    /// Human-readable log of every anomaly detected and repair action performed.
    pub repair_log: Vec<String>,
    /// Object numbers that could not be parsed or recovered.
    pub unreadable_objects: Vec<u32>,
    /// Number of live objects written into the repaired PDF.
    pub recovered_objects: usize,
    /// Number of xref generation mismatches corrected against object headers.
    pub generation_fixes: usize,
    /// Whether the input document contained digital signatures.
    pub had_signatures: bool,
    /// Whether a forced rewrite proceeded despite existing signatures.
    pub forced_signed_rewrite: bool,
    /// Whether an object-header scan / xref rebuild was required.
    pub rebuilt_xref: bool,
}

/// Parsed `N G obj` header located during scanning or validation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ObjHeader {
    pub(crate) num: u32,
    pub(crate) gen: u16,
    pub(crate) offset: u64,
}

/// Peek an `N G obj` header at `offset` without parsing the object body.
pub(crate) fn peek_object_header(data: &[u8], offset: usize) -> Option<(u32, u16)> {
    if offset >= data.len() {
        return None;
    }
    let mut lex = Lexer::at(data, offset);
    lex.skip_whitespace();
    let num = match lex.next_token().ok()? {
        Token::Int(v) if v >= 0 => u32::try_from(v).ok()?,
        _ => return None,
    };
    let gen = match lex.next_token().ok()? {
        Token::Int(v) if (0..=65535).contains(&v) => v as u16,
        _ => return None,
    };
    match lex.next_token().ok()? {
        Token::Keyword(k) if k == "obj" => Some((num, gen)),
        _ => None,
    }
}

/// Scan `data` for all `N G obj` headers, choosing the latest parseable revision
/// per object number (and recording unreadable object numbers whose bodies fail to parse).
pub(crate) fn scan_object_headers(data: &[u8]) -> (HashMap<u32, ObjHeader>, Vec<u32>, Vec<String>) {
    let mut found: HashMap<u32, ObjHeader> = HashMap::new();
    let mut unreadable: BTreeSet<u32> = BTreeSet::new();
    let mut log: Vec<String> = Vec::new();

    let mut i = 0usize;
    while i + 3 < data.len() {
        if !data[i].is_ascii_digit() {
            i += 1;
            continue;
        }
        let start = i;
        if start > 0 && is_regular(data[start - 1]) {
            i += 1;
            continue;
        }
        let mut j = i;
        while j < data.len() && data[j].is_ascii_digit() {
            j += 1;
        }
        let Some(num) = std::str::from_utf8(&data[i..j])
            .ok()
            .and_then(|s| s.parse::<u32>().ok())
        else {
            i = j;
            continue;
        };
        let mut lex = Lexer::at(data, j);
        lex.skip_whitespace();
        let gen = match lex.next_token() {
            Ok(Token::Int(g)) if (0..=65535).contains(&g) => g as u16,
            _ => {
                i = j;
                continue;
            }
        };
        lex.skip_whitespace();
        if !lex.starts_with(b"obj") {
            i = j;
            continue;
        }
        let after_obj = lex.pos + 3;
        // Skip false positives inside streams where `obj` is immediately part of a word.
        if after_obj < data.len() && is_regular(data[after_obj]) {
            i = after_obj;
            continue;
        }

        // Only replace an existing intact entry when the new occurrence actually parses.
        match parse_indirect_at_in(data, start, None) {
            Ok((_, parsed_ref)) if parsed_ref.num == num => {
                found.insert(
                    num,
                    ObjHeader {
                        num,
                        gen: parsed_ref.gen,
                        offset: start as u64,
                    },
                );
                unreadable.remove(&num);
            }
            Err(e) => {
                if !found.contains_key(&num) {
                    unreadable.insert(num);
                    log.push(format!(
                        "object {num} {gen} at byte {start} could not be parsed: {e}"
                    ));
                } else {
                    log.push(format!(
                        "ignored truncated/unreadable later revision of object {num} {gen} at byte {start}: {e}"
                    ));
                }
            }
            Ok(_) => {}
        }
        i = after_obj;
    }

    (found, unreadable.into_iter().collect(), log)
}

/// Check whether `data` contains trailing non-whitespace bytes after the final
/// `%%EOF` following `startxref` that look like a truncated incremental update.
pub(crate) fn detect_truncated_trailing_update(data: &[u8]) -> Option<String> {
    let sx_off = find_startxref(data)? as usize;
    if sx_off >= data.len() {
        return None;
    }
    let tail = &data[sx_off..];
    let eof_needle = b"%%EOF";
    let eof_rel = tail.windows(eof_needle.len()).position(|w| w == eof_needle)?;
    let after_eof = sx_off + eof_rel + eof_needle.len();
    let rest = &data[after_eof..];
    let has_content = rest.iter().any(|b| !matches!(b, b' ' | b'\r' | b'\n' | b'\t' | 0x00));
    if !has_content {
        return None;
    }
    // Only flag as a truncated update if it contains PDF revision keywords.
    let looks_like_update = rest.windows(3).any(|w| w == b"obj")
        || rest.windows(4).any(|w| w == b"xref")
        || rest.windows(7).any(|w| w == b"trailer");
    if looks_like_update {
        Some(format!(
            "truncated trailing update detected after %%EOF at byte {after_eof} ({} trailing bytes)",
            rest.len()
        ))
    } else {
        None
    }
}

/// Detect whether a PDF contains any digital signature objects or signed `/FT /Sig` fields.
pub(crate) fn detect_signatures(doc: &Document) -> bool {
    // 1. Walk /Catalog -> /AcroForm -> /Fields (bounded against cycles/depth).
    if let Some(root_ref) = doc.catalog_ref() {
        if let Ok(catalog) = doc.get_ref(root_ref) {
            if let Some(acro) = catalog.get("AcroForm").map(|o| doc.resolve(o)) {
                if let Some(fields) = acro.get("Fields").map(|o| doc.resolve(o)) {
                    if let Some(arr) = fields.as_array() {
                        let mut visited = HashSet::new();
                        let mut nodes = 0usize;
                        for f in arr {
                            if field_has_signature(doc, f, 0, &mut visited, &mut nodes) {
                                return true;
                            }
                        }
                    }
                }
            }
        }
    }

    // 2. Fallback for damaged catalogs / detached signature dictionaries:
    // check raw bytes near each live `InFile` object before parsing it.
    let raw = doc.raw_bytes();
    for (&num, &entry) in doc.xref_entries() {
        let XrefEntry::InFile { offset, gen } = entry else {
            continue;
        };
        let off = offset as usize;
        if off >= raw.len() {
            continue;
        }
        let end = raw.len().min(off.saturating_add(4096));
        let slice = &raw[off..end];
        let mentions_sig = slice.windows(4).any(|w| w == b"/Sig");
        let mentions_br = slice.windows(10).any(|w| w == b"/ByteRange");
        if mentions_sig && mentions_br {
            if let Ok(obj) = doc.get_ref(Ref::new(num, gen)) {
                if is_signature_dict(&obj) {
                    return true;
                }
            }
        }
    }
    false
}

fn field_has_signature(
    doc: &Document,
    field_obj: &Object,
    depth: usize,
    visited: &mut HashSet<u32>,
    nodes: &mut usize,
) -> bool {
    if depth > MAX_SIG_WALK_DEPTH || *nodes >= MAX_SIG_WALK_NODES {
        return false;
    }
    *nodes += 1;
    if let Object::Ref(r) = field_obj {
        if !visited.insert(r.num) {
            return false;
        }
    }
    let field = doc.resolve(field_obj);
    let Some(dict) = field.as_dict() else {
        return false;
    };
    if dict
        .get("FT")
        .map(|o| doc.resolve(o))
        .and_then(|o| o.as_name().map(|s| s == "Sig"))
        .unwrap_or(false)
    {
        if let Some(v_obj) = dict.get("V") {
            let v = doc.resolve(v_obj);
            if is_signature_dict(&v) {
                return true;
            }
        }
    }
    if let Some(kids) = dict.get("Kids").map(|o| doc.resolve(o)) {
        if let Some(arr) = kids.as_array() {
            for k in arr {
                if field_has_signature(doc, k, depth + 1, visited, nodes) {
                    return true;
                }
            }
        }
    }
    false
}

fn is_signature_dict(obj: &Object) -> bool {
    let Some(d) = obj.as_dict() else {
        return false;
    };
    let type_is_sig = d.get("Type").and_then(|o| o.as_name()) == Some("Sig");
    let has_byte_range = d.get("ByteRange").is_some();
    let has_contents = d.get("Contents").is_some();
    (type_is_sig && (has_byte_range || has_contents)) || (has_byte_range && has_contents)
}

/// Normalize every `Object::Ref` whose object number is present in `live_nums`
/// to generation `0` so the rewritten PDF has no stale non-zero generation refs.
fn normalize_refs_to_gen0(obj: Object, live_nums: &HashSet<u32>) -> Object {
    enum Frame {
        Array {
            rest: std::vec::IntoIter<Object>,
            out: Vec<Object>,
        },
        Dict {
            key: String,
            rest: std::collections::btree_map::IntoIter<String, Object>,
            out: Dict,
        },
        Stream {
            key: String,
            rest: std::collections::btree_map::IntoIter<String, Object>,
            out: Dict,
            raw: Vec<u8>,
            inline: bool,
        },
    }

    let mut stack: Vec<Frame> = Vec::new();
    let mut next = obj;
    'descend: loop {
        let mut val = match next {
            Object::Ref(r) if live_nums.contains(&r.num) => Object::Ref(Ref::new(r.num, 0)),
            Object::Array(items) => {
                let mut rest = items.into_iter();
                if let Some(first) = rest.next() {
                    stack.push(Frame::Array {
                        rest,
                        out: Vec::new(),
                    });
                    next = first;
                    continue 'descend;
                }
                Object::Array(Vec::new())
            }
            Object::Dict(d) => {
                let mut rest = d.into_iter();
                if let Some((key, value)) = rest.next() {
                    stack.push(Frame::Dict {
                        key,
                        rest,
                        out: Dict::new(),
                    });
                    next = value;
                    continue 'descend;
                }
                Object::Dict(Dict::new())
            }
            Object::Stream(s) => {
                let mut rest = s.dict.into_iter();
                if let Some((key, value)) = rest.next() {
                    stack.push(Frame::Stream {
                        key,
                        rest,
                        out: Dict::new(),
                        raw: s.raw,
                        inline: s.inline,
                    });
                    next = value;
                    continue 'descend;
                }
                Object::Stream(crate::object::Stream {
                    dict: Dict::new(),
                    raw: s.raw,
                    inline: s.inline,
                })
            }
            other => other,
        };

        loop {
            let Some(frame) = stack.last_mut() else {
                return val;
            };
            match frame {
                Frame::Array { rest, out } => {
                    out.push(val);
                    if let Some(item) = rest.next() {
                        next = item;
                        continue 'descend;
                    }
                    let Some(Frame::Array { out, .. }) = stack.pop() else {
                        unreachable!()
                    };
                    val = Object::Array(out);
                }
                Frame::Dict { key, rest, out } => {
                    let prev_key = std::mem::take(key);
                    out.insert(prev_key, val);
                    if let Some((next_key, next_val)) = rest.next() {
                        *key = next_key;
                        next = next_val;
                        continue 'descend;
                    }
                    let Some(Frame::Dict { out, .. }) = stack.pop() else {
                        unreachable!()
                    };
                    val = Object::Dict(out);
                }
                Frame::Stream { key, rest, out, .. } => {
                    let prev_key = std::mem::take(key);
                    out.insert(prev_key, val);
                    if let Some((next_key, next_val)) = rest.next() {
                        *key = next_key;
                        next = next_val;
                        continue 'descend;
                    }
                    let Some(Frame::Stream {
                        out, raw, inline, ..
                    }) = stack.pop()
                    else {
                        unreachable!()
                    };
                    val = Object::Stream(crate::object::Stream {
                        dict: out,
                        raw,
                        inline,
                    });
                }
            }
        }
    }
}

/// Repair a potentially damaged PDF into a fresh, clean cross-reference table.
///
/// Refuses to perform a destructive full rewrite on digitally signed documents;
/// use [`repair_pdf_with_options`] with `force: true` to override explicitly.
pub fn repair_pdf(bytes: &[u8]) -> Result<(Vec<u8>, RepairReport)> {
    repair_pdf_with_options(bytes, &RepairOptions::default())
}

/// Repair a potentially damaged PDF with explicit options (e.g. `force` for
/// signed documents or `password` for encrypted documents).
pub fn repair_pdf_with_options(
    bytes: &[u8],
    options: &RepairOptions,
) -> Result<(Vec<u8>, RepairReport)> {
    let pw = options.password.as_deref().unwrap_or(b"");
    let doc = Document::from_bytes_with_password(bytes.to_vec(), pw)?;

    let had_signatures = doc.has_signatures();
    if had_signatures && !options.force {
        return Err(Error::Unsupported(
            "document is digitally signed; full rewrite would invalidate signatures (pass force: true to override)".into(),
        ));
    }

    let mut report = RepairReport {
        repair_log: doc.repair_log().to_vec(),
        unreadable_objects: doc.unreadable_objects().to_vec(),
        generation_fixes: doc.generation_fixes(),
        had_signatures,
        forced_signed_rewrite: had_signatures && options.force,
        rebuilt_xref: doc.rebuilt_xref(),
        ..Default::default()
    };

    let Some(root_ref) = doc.catalog_ref() else {
        return Err(Error::Syntax {
            offset: 0,
            msg: "cannot repair PDF: no /Catalog object found".into(),
        });
    };

    let encrypt_num = doc.encrypt_object_number();
    let mut entries: Vec<(u32, XrefEntry)> = doc
        .xref_entries()
        .map(|(&num, &entry)| (num, entry))
        .collect();
    entries.sort_by_key(|(num, _)| *num);

    let mut unreadable_set: BTreeSet<u32> = report.unreadable_objects.iter().copied().collect();
    let mut loaded: BTreeMap<u32, Object> = BTreeMap::new();

    for (num, entry) in entries {
        if matches!(entry, XrefEntry::Free { .. }) || Some(num) == encrypt_num {
            continue;
        }
        let gen = match entry {
            XrefEntry::InFile { gen, .. } => gen,
            XrefEntry::InStream { .. } => 0,
            XrefEntry::Free { .. } => continue,
        };
        let obj = match doc.get_ref(Ref::new(num, gen)) {
            Ok(o) => o,
            Err(e) => {
                unreadable_set.insert(num);
                report
                    .repair_log
                    .push(format!("object {num} {gen} unreadable during rebuild: {e}"));
                continue;
            }
        };
        // Drop obsolete cross-reference and object-stream wrappers now that all
        // live objects are unpacked into a fresh classic xref table.
        if num != root_ref.num {
            if let Some(t) = obj.as_dict().and_then(|d| d.get("Type")).and_then(|o| o.as_name()) {
                if matches!(t, "XRef" | "ObjStm") {
                    continue;
                }
            }
        }
        if !matches!(obj, Object::Null) {
            loaded.insert(num, obj);
        }
    }

    if !loaded.contains_key(&root_ref.num) {
        return Err(Error::Syntax {
            offset: 0,
            msg: format!(
                "cannot repair PDF: /Catalog object {} is unreadable",
                root_ref
            ),
        });
    }

    let live_nums: HashSet<u32> = loaded.keys().copied().collect();
    let mut builder = PdfBuilder::new();
    for (num, obj) in loaded {
        let normalized = normalize_refs_to_gen0(obj, &live_nums);
        builder.insert(Ref::new(num, 0), normalized);
    }
    builder.root = Some(Ref::new(root_ref.num, 0));
    if let Some(Object::Ref(info_ref)) = doc.trailer().get("Info") {
        if live_nums.contains(&info_ref.num) {
            builder.info = Some(Ref::new(info_ref.num, 0));
        }
    }
    if let Some(Object::Array(id_arr)) = doc.trailer().get("ID") {
        if let Some(Object::Str(id0)) = id_arr.first() {
            builder.id0 = id0.clone();
        }
        if let Some(Object::Str(id1)) = id_arr.get(1) {
            builder.id1 = id1.clone();
        } else {
            builder.id1 = builder.id0.clone();
        }
    }

    if report.forced_signed_rewrite {
        report.repair_log.push(
            "forced full rewrite on digitally signed document; existing signatures were invalidated".into(),
        );
    }
    report.recovered_objects = builder.objects.len();
    report.unreadable_objects = unreadable_set.into_iter().collect();

    let out = match doc.security() {
        Some(sec) => builder.finish_encrypted(sec)?,
        None => builder.finish()?,
    };
    Ok((out, report))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::tests::minimal_pdf;

    fn build_signed_pdf() -> Vec<u8> {
        let mut b = PdfBuilder::new();
        let pages = b.add(Object::dict([
            ("Type", Object::name("Pages")),
            ("Kids", Object::Array(vec![])),
            ("Count", Object::Int(0)),
        ]));
        let sig_val = b.add(Object::dict([
            ("Type", Object::name("Sig")),
            ("Filter", Object::name("Adobe.PPKLite")),
            (
                "ByteRange",
                Object::Array(vec![
                    Object::Int(0),
                    Object::Int(10),
                    Object::Int(20),
                    Object::Int(30),
                ]),
            ),
            ("Contents", Object::Str(vec![0xDE, 0xAD, 0xBE, 0xEF])),
        ]));
        let sig_field = b.add(Object::dict([
            ("FT", Object::name("Sig")),
            ("T", Object::Str(b"Sig1".to_vec())),
            ("V", Object::Ref(sig_val)),
        ]));
        let acro = b.add(Object::dict([(
            "Fields",
            Object::Array(vec![Object::Ref(sig_field)]),
        )]));
        let root = b.add(Object::dict([
            ("Type", Object::name("Catalog")),
            ("Pages", Object::Ref(pages)),
            ("AcroForm", Object::Ref(acro)),
        ]));
        b.root = Some(root);
        b.finish().unwrap()
    }

    #[test]
    fn repairs_truncated_trailing_update_and_logs() {
        let mut bytes = minimal_pdf();
        bytes.extend_from_slice(b"\n6 0 obj\n<< /Title (Truncated");
        let doc = Document::from_bytes(bytes.clone()).unwrap();
        assert!(!doc.repair_log().is_empty());
        assert!(doc.unreadable_objects().contains(&6));

        let (repaired, report) = repair_pdf(&bytes).unwrap();
        assert!(!report.repair_log.is_empty());
        assert!(report.unreadable_objects.contains(&6));
        let clean = Document::from_bytes(repaired).unwrap();
        assert!(clean.repair_log().is_empty());
        assert!(clean.catalog_ref().is_some());
    }

    #[test]
    fn repairs_missing_prev_pointer() {
        let mut pdf = minimal_pdf();
        let len_before = pdf.len();
        pdf.extend_from_slice(b"6 0 obj\n<< /Title (Added) >>\nendobj\n");
        let xref_pos = pdf.len();
        // Deliberately omit /Prev so objects 1..=5 disappear from the head xref.
        pdf.extend_from_slice(
            format!(
                "xref\n6 1\n{len_before:010} 00000 n \ntrailer\n<< /Size 7 /Root 1 0 R /Info 6 0 R >>\nstartxref\n{xref_pos}\n%%EOF\n"
            )
            .as_bytes(),
        );

        let doc = Document::from_bytes(pdf.clone()).unwrap();
        assert!(!doc.repair_log().is_empty());
        assert!(doc.get_ref(Ref::new(1, 0)).unwrap().as_dict().is_some());
        assert_eq!(
            doc.get_ref(Ref::new(6, 0)).unwrap().get("Title"),
            Some(&Object::Str(b"Added".to_vec()))
        );

        let (repaired, report) = repair_pdf(&pdf).unwrap();
        assert!(report.recovered_objects >= 6);
        let clean = Document::from_bytes(repaired).unwrap();
        assert!(clean.repair_log().is_empty());
        assert_eq!(clean.object_count(), 6);
    }

    #[test]
    fn repairs_corrupt_hybrid_xref_stm_and_logs() {
        let mut pdf = Vec::new();
        pdf.extend_from_slice(b"%PDF-1.7\n");
        let off1 = pdf.len();
        pdf.extend_from_slice(b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n");
        let off2 = pdf.len();
        pdf.extend_from_slice(b"2 0 obj\n<< /Type /Pages /Kids [] /Count 0 >>\nendobj\n");
        let xref_pos = pdf.len();
        pdf.extend_from_slice(
            format!(
                "xref\n0 3\n0000000000 65535 f \n{off1:010} 00000 n \n{off2:010} 00000 n \ntrailer\n<< /Size 3 /Root 1 0 R /XRefStm 999999 >>\nstartxref\n{xref_pos}\n%%EOF\n"
            )
            .as_bytes(),
        );
        let doc = Document::from_bytes(pdf.clone()).unwrap();
        assert!(doc
            .repair_log()
            .iter()
            .any(|m| m.contains("XRefStm")));
        let (repaired, report) = repair_pdf(&pdf).unwrap();
        assert!(report.repair_log.iter().any(|m| m.contains("XRefStm")));
        let clean = Document::from_bytes(repaired).unwrap();
        assert!(clean.repair_log().is_empty());
    }

    #[test]
    fn corrects_generation_mismatch_and_normalizes_refs() {
        let mut pdf = Vec::new();
        pdf.extend_from_slice(b"%PDF-1.7\n");
        let off1 = pdf.len();
        pdf.extend_from_slice(b"1 0 obj\n<< /Type /Catalog /Info 2 1 R >>\nendobj\n");
        let off2 = pdf.len();
        pdf.extend_from_slice(b"2 1 obj\n<< /Title (Mismatch) >>\nendobj\n");
        let xref_pos = pdf.len();
        // Object 2 wrongly claims generation 0 in the xref table.
        pdf.extend_from_slice(
            format!(
                "xref\n0 3\n0000000000 65535 f \n{off1:010} 00000 n \n{off2:010} 00000 n \ntrailer\n<< /Size 3 /Root 1 0 R /Info 2 1 R >>\nstartxref\n{xref_pos}\n%%EOF\n"
            )
            .as_bytes(),
        );

        let doc = Document::from_bytes(pdf.clone()).unwrap();
        assert!(doc
            .repair_log()
            .iter()
            .any(|m| m.contains("generation mismatch")));
        assert_eq!(
            doc.get_ref(Ref::new(2, 1)).unwrap().get("Title"),
            Some(&Object::Str(b"Mismatch".to_vec()))
        );

        let (repaired, report) = repair_pdf(&pdf).unwrap();
        assert_eq!(report.generation_fixes, 1);
        let clean = Document::from_bytes(repaired).unwrap();
        assert!(clean.repair_log().is_empty());
        assert_eq!(
            clean.get_ref(Ref::new(2, 0)).unwrap().get("Title"),
            Some(&Object::Str(b"Mismatch".to_vec()))
        );
        // Catalog's /Info ref must now point at 2 0 R.
        let cat = clean.get_ref(clean.catalog_ref().unwrap()).unwrap();
        assert_eq!(cat.get("Info"), Some(&Object::Ref(Ref::new(2, 0))));
    }

    #[test]
    fn guards_signed_pdf_unless_forced() {
        let signed = build_signed_pdf();
        let doc = Document::from_bytes(signed.clone()).unwrap();
        assert!(doc.has_signatures());

        assert!(matches!(repair_pdf(&signed), Err(Error::Unsupported(_))));

        let (repaired, report) = repair_pdf_with_options(
            &signed,
            &RepairOptions {
                force: true,
                password: None,
            },
        )
        .unwrap();
        assert!(report.had_signatures);
        assert!(report.forced_signed_rewrite);
        assert!(report
            .repair_log
            .iter()
            .any(|m| m.contains("signatures were invalidated")));
        assert!(Document::from_bytes(repaired).unwrap().catalog_ref().is_some());
    }

    #[test]
    fn repair_records_unreadable_object_and_preserves_encryption() {
        let mut b = PdfBuilder::new();
        let root = b.add(Object::dict([("Type", Object::name("Catalog"))]));
        let info = b.add(Object::dict([("Title", Object::Str(b"Secret".to_vec()))]));
        b.root = Some(root);
        b.info = Some(info);
        b.id0 = b"0123456789abcdef".to_vec();
        b.id1 = b"0123456789abcdef".to_vec();
        let sec = crate::security::SecurityHandler::new_aes256(
            "pw",
            "owner",
            crate::security::permissions::ALL,
            &b.id0,
        );
        let mut enc_pdf = b.finish_encrypted(&sec).unwrap();
        // Append a corrupt truncated object.
        enc_pdf.extend_from_slice(b"\n9 0 obj\n<< /Bad");

        let (repaired, report) = repair_pdf_with_options(
            &enc_pdf,
            &RepairOptions {
                force: false,
                password: Some(b"pw".to_vec()),
            },
        )
        .unwrap();
        assert!(report.unreadable_objects.contains(&9));
        assert!(Document::from_bytes(repaired.clone()).is_err());
        let reopened = Document::from_bytes_with_password(repaired, b"pw").unwrap();
        assert_eq!(
            reopened.get_ref(info).unwrap().get("Title"),
            Some(&Object::Str(b"Secret".to_vec()))
        );
    }
}
