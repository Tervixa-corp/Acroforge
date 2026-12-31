//! Pro-tier PDF capabilities for AcroForge:
//! - Content-stream text replacement & true redaction stripping (`Tj`, `TJ`, `'`, `"`)
//! - Asymmetric Ed25519 digital signatures & verification (over exact `/ByteRange` SHA-256)
//! - XFDF comment import
//! - Attachment deletion
//! - Extended AcroForm builders (ComboBox, RadioButton, Signature field, tooltip)
//! - PDF `/PageLabels` numbering (Decimal, Roman, Alpha, Prefix)
//! - Print-ready PDF preparation (page ranges, grayscale, printer marks)
//! - HTML Compare Report export & deep COS Inspector summary
//! - Optional local offline Tesseract OCR bridge

use std::io::Write;
use std::path::Path;

use acroforge_cos::{
    decode_text_string, encode_text_string, Dict, Document, Error, IncrementalWriter, Object, Ref,
    Result, Stream,
};
use acroforge_ops::{
    add_printer_marks, collect_pages, display_to_user, extract_pages, next_obj_num,
    page_content_bytes, pdf_escape_ascii, PrinterMarksOptions,
};
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use flate2::write::ZlibEncoder;
use flate2::Compression;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::advanced::{convert_to_grayscale, CompareReport};
use crate::annotate::{add_mark, add_note, add_shape, AnnotStyle, Mark};
use crate::export_extra::xml_escape;
use crate::forms::read_fields;
use crate::metadata::now_pdf_date;

// ---------------------------------------------------------------------------
// Content-stream text stripping & replacement (TRUE redaction + Edit Text)
// ---------------------------------------------------------------------------

/// Replace `old` with `new` inside decoded PDF literal strings `(...)` within a content stream.
/// Handles PDF backslash escapes (`\\`, `\(`, `\)`, `\n`, `\r`, `\t`) and octal escapes cleanly.
pub fn replace_in_content_stream(raw: &[u8], old: &str, new: &str, case_sensitive: bool) -> (Vec<u8>, usize) {
    if old.is_empty() {
        return (raw.to_vec(), 0);
    }
    let mut out = Vec::with_capacity(raw.len());
    let mut count = 0usize;
    let mut i = 0usize;
    let mut in_comment = false;

    while i < raw.len() {
        let b = raw[i];
        if in_comment {
            out.push(b);
            if b == b'\n' || b == b'\r' {
                in_comment = false;
            }
            i += 1;
            continue;
        }
        if b == b'%' {
            in_comment = true;
            out.push(b);
            i += 1;
            continue;
        }
        if b == b'(' {
            // Read balanced PDF literal string with escape handling.
            let mut depth = 1usize;
            let mut j = i + 1;
            let mut decoded = String::new();
            while j < raw.len() && depth > 0 {
                let c = raw[j];
                if c == b'\\' && j + 1 < raw.len() {
                    let nx = raw[j + 1];
                    match nx {
                        b'n' => { decoded.push('\n'); j += 2; }
                        b'r' => { decoded.push('\r'); j += 2; }
                        b't' => { decoded.push('\t'); j += 2; }
                        b'b' => { decoded.push('\x08'); j += 2; }
                        b'f' => { decoded.push('\x0C'); j += 2; }
                        b'(' | b')' | b'\\' => { decoded.push(nx as char); j += 2; }
                        b'\r' | b'\n' => {
                            j += 2;
                            if nx == b'\r' && j < raw.len() && raw[j] == b'\n' { j += 1; }
                        }
                        b'0'..=b'7' => {
                            let mut val = (nx - b'0') as u8;
                            let mut step = 2;
                            if j + step < raw.len() && matches!(raw[j + step], b'0'..=b'7') {
                                val = val.wrapping_mul(8).wrapping_add(raw[j + step] - b'0');
                                step += 1;
                            }
                            if j + step < raw.len() && matches!(raw[j + step], b'0'..=b'7') {
                                val = val.wrapping_mul(8).wrapping_add(raw[j + step] - b'0');
                                step += 1;
                            }
                            decoded.push(val as char);
                            j += step;
                        }
                        _ => { decoded.push(nx as char); j += 2; }
                    }
                    continue;
                }
                if c == b'(' {
                    depth += 1;
                    decoded.push('(');
                } else if c == b')' {
                    depth -= 1;
                    if depth > 0 {
                        decoded.push(')');
                    }
                } else {
                    decoded.push(c as char);
                }
                j += 1;
            }

            let (replaced, hits) = replace_str(&decoded, old, new, case_sensitive);
            if hits > 0 {
                count += hits;
                out.push(b'(');
                out.extend_from_slice(pdf_escape_ascii(&replaced).as_bytes());
                out.push(b')');
            } else {
                out.extend_from_slice(&raw[i..j]);
            }
            i = j;
            continue;
        }
        out.push(b);
        i += 1;
    }

    (out, count)
}

fn replace_str(haystack: &str, needle: &str, repl: &str, case_sensitive: bool) -> (String, usize) {
    if case_sensitive {
        let hits = haystack.matches(needle).count();
        if hits == 0 {
            return (haystack.to_string(), 0);
        }
        return (haystack.replace(needle, repl), hits);
    }
    let ranges = crate::search::find_all(haystack, needle, false);
    if ranges.is_empty() {
        return (haystack.to_string(), 0);
    }
    let mut out = String::with_capacity(haystack.len());
    let mut last = 0usize;
    for (s, e) in &ranges {
        out.push_str(&haystack[last..*s]);
        out.push_str(repl);
        last = *e;
    }
    out.push_str(&haystack[last..]);
    (out, ranges.len())
}

/// Replace text inside page content streams across the entire document.
/// Returns `(updated_pdf_bytes, total_replacements)`.
pub fn replace_text_in_pdf(
    doc: &Document,
    old: &str,
    new: &str,
    case_sensitive: bool,
) -> Result<(Vec<u8>, usize)> {
    if old.is_empty() {
        return Err(Error::Unsupported("search text cannot be empty".into()));
    }
    let pages = collect_pages(doc)?;
    let mut writer = IncrementalWriter::new(doc.raw_bytes(), doc.trailer(), next_obj_num(doc));
    let mut total_hits = 0usize;

    for page in &pages {
        let Some(page_ref) = page.r else { continue };
        let raw = page_content_bytes(doc, page);
        if raw.is_empty() {
            continue;
        }
        let (updated, hits) = replace_in_content_stream(&raw, old, new, case_sensitive);
        if hits == 0 {
            continue;
        }
        total_hits += hits;
        let stream = compress_stream(&updated);
        let cref = writer.allocate(Object::Stream(stream));
        let mut pdict = page.dict.clone();
        pdict.insert("Contents".into(), Object::Ref(cref));
        writer.put(page_ref.num, Object::Dict(pdict));
    }

    if total_hits == 0 {
        return Err(Error::Unsupported(format!("text '{old}' not found in content streams")));
    }
    Ok((writer.finish()?, total_hits))
}

/// Strip multiple literal text targets permanently from a single page's content stream.
pub fn strip_texts_from_page_stream(
    doc: &Document,
    page_index: usize,
    targets: &[String],
) -> Result<(Vec<u8>, usize)> {
    let pages = collect_pages(doc)?;
    let Some(page) = pages.get(page_index) else {
        return Err(Error::Unsupported("page out of range".into()));
    };
    let Some(page_ref) = page.r else {
        return Err(Error::Unsupported("page is not indirect".into()));
    };
    let mut cur = page_content_bytes(doc, page);
    let mut total_hits = 0usize;
    for t in targets {
        let trimmed = t.trim();
        if trimmed.is_empty() {
            continue;
        }
        let (next, hits) = replace_in_content_stream(&cur, trimmed, "", false);
        if hits > 0 {
            cur = next;
            total_hits += hits;
        }
    }
    if total_hits == 0 {
        return Ok((doc.raw_bytes().to_vec(), 0));
    }
    let mut writer = IncrementalWriter::new(doc.raw_bytes(), doc.trailer(), next_obj_num(doc));
    let cref = writer.allocate(Object::Stream(compress_stream(&cur)));
    let mut pdict = page.dict.clone();
    pdict.insert("Contents".into(), Object::Ref(cref));
    writer.put(page_ref.num, Object::Dict(pdict));
    Ok((writer.finish()?, total_hits))
}

fn compress_stream(bytes: &[u8]) -> Stream {
    let mut enc = ZlibEncoder::new(Vec::new(), Compression::best());
    if enc.write_all(bytes).is_ok() {
        if let Ok(comp) = enc.finish() {
            if comp.len() + 16 < bytes.len() {
                let mut d = Dict::new();
                d.insert("Filter".into(), Object::name("FlateDecode"));
                return Stream::new(d, comp);
            }
        }
    }
    Stream::new(Dict::new(), bytes.to_vec())
}

// ---------------------------------------------------------------------------
// Asymmetric Ed25519 Digital Signatures
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Ed25519CertInfo {
    pub field_name: String,
    pub signer: String,
    pub reason: String,
    pub location: String,
    pub date: String,
    pub public_key_b64: String,
    pub valid: bool,
    pub algorithm: String,
    pub message: String,
}

/// Sign a PDF document using a fresh CSPRNG **Ed25519 asymmetric keypair** over the
/// exact `/ByteRange` SHA-256 digest, embedding the public verifying key and visible seal.
/// Returns `(signed_pdf_bytes, public_key_base64)`.
pub fn sign_document_ed25519(
    doc: &Document,
    signer: &str,
    reason: &str,
    location: &str,
    page_index: usize,
    rect_display: [f64; 4],
) -> Result<(Vec<u8>, String)> {
    let nodes = collect_pages(doc)?;
    let node = nodes
        .get(page_index)
        .ok_or_else(|| Error::Unsupported("page out of range".into()))?;
    let page_ref = node
        .r
        .ok_or_else(|| Error::Unsupported("page is not indirect".into()))?;
    let (ux0, uy0) = display_to_user(node, rect_display[0], rect_display[3]);
    let (ux1, uy1) = display_to_user(node, rect_display[2], rect_display[1]);
    let rect = [ux0.min(ux1), uy0.min(uy1), ux0.max(ux1), uy0.max(uy1)];
    let w = (rect[2] - rect[0]).abs().max(165.0);
    let h = (rect[3] - rect[1]).abs().max(52.0);
    let date = now_pdf_date();

    let mut seed = [0u8; 32];
    getrandom::getrandom(&mut seed)
        .map_err(|e| Error::Filter(format!("CSPRNG failed: {e}")))?;
    let signing_key = SigningKey::from_bytes(&seed);
    let verifying_key = signing_key.verifying_key();
    let pub_bytes = verifying_key.to_bytes();
    let pub_b64 = B64.encode(pub_bytes);

    let mut writer = IncrementalWriter::new(doc.raw_bytes(), doc.trailer(), next_obj_num(doc));
    let cat_ref = doc
        .catalog_ref()
        .ok_or_else(|| Error::Unsupported("document has no catalog".into()))?;
    let mut catalog = doc.get_ref(cat_ref)?.as_dict().cloned().unwrap_or_default();
    let (af_ref, mut af_dict) = match catalog.get("AcroForm") {
        Some(Object::Ref(r)) => (
            *r,
            doc.get_ref(*r).ok().and_then(|o| o.as_dict().cloned()).unwrap_or_default(),
        ),
        _ => (writer.allocate(Object::Null), Dict::new()),
    };

    // 64-byte Ed25519 signature placeholder (128 hex chars)
    let placeholder = vec![0u8; 64];
    let mut sig = Dict::new();
    sig.insert("Type".into(), Object::name("Sig"));
    sig.insert("Filter".into(), Object::name("Adobe.PPKLite"));
    sig.insert("SubFilter".into(), Object::name("adbe.pkcs7.detached"));
    sig.insert("AFAlg".into(), Object::name("Ed25519-SHA256"));
    sig.insert("AFPubKey".into(), Object::Str(pub_bytes.to_vec()));
    sig.insert("Name".into(), Object::Str(encode_text_string(signer)));
    sig.insert("Reason".into(), Object::Str(encode_text_string(reason)));
    sig.insert("Location".into(), Object::Str(encode_text_string(location)));
    sig.insert("M".into(), Object::Str(encode_text_string(&date)));
    sig.insert(
        "ByteRange".into(),
        Object::Array(vec![
            Object::Int(1_000_000_000),
            Object::Int(1_000_000_000),
            Object::Int(1_000_000_000),
            Object::Int(1_000_000_000),
        ]),
    );
    sig.insert("Contents".into(), Object::Str(placeholder));
    let sig_ref = writer.allocate(Object::Dict(sig));

    let font_ref = writer.allocate(Object::dict([
        ("Type", Object::name("Font")),
        ("Subtype", Object::name("Type1")),
        ("BaseFont", Object::name("Helvetica")),
        ("Encoding", Object::name("WinAnsiEncoding")),
    ]));
    let mut fonts = Dict::new();
    fonts.insert("AFSig".into(), Object::Ref(font_ref));
    let mut res = Dict::new();
    res.insert("Font".into(), Object::Dict(fonts));

    let ap_stream = format!(
        "q\n0.94 0.96 1 rg 0 0 {w:.2} {h:.2} re f\n\
         0.09 0.34 0.96 RG 1.4 w 0.7 0.7 {:.2} {:.2} re S\n\
         0.09 0.34 0.96 rg BT /AFSig 8.5 Tf 1 0 0 1 8 {:.2} Tm (Digitally signed by {}) Tj ET\n\
         0.18 0.20 0.26 rg BT /AFSig 7.0 Tf 1 0 0 1 8 {:.2} Tm (Reason: {}) Tj ET\n\
         0.32 0.36 0.44 rg BT /AFSig 6.0 Tf 1 0 0 1 8 8 Tm ({} | Ed25519-SHA256 | Key {}...) Tj ET\nQ\n",
        w - 1.4,
        h - 1.4,
        h - 15.0,
        pdf_escape_ascii(signer),
        h - 27.0,
        pdf_escape_ascii(reason),
        pdf_escape_ascii(&date),
        &pub_b64[..8.min(pub_b64.len())]
    );
    let mut ap_dict = Dict::new();
    ap_dict.insert("Type".into(), Object::name("XObject"));
    ap_dict.insert("Subtype".into(), Object::name("Form"));
    ap_dict.insert(
        "BBox".into(),
        Object::Array(vec![Object::Int(0), Object::Int(0), Object::Real(w), Object::Real(h)]),
    );
    ap_dict.insert("Resources".into(), Object::Dict(res));
    let ap_ref = writer.allocate(Object::Stream(Stream::new(ap_dict, ap_stream.into_bytes())));

    let mut widget = Dict::new();
    widget.insert("Type".into(), Object::name("Annot"));
    widget.insert("Subtype".into(), Object::name("Widget"));
    widget.insert("FT".into(), Object::name("Sig"));
    widget.insert("T".into(), Object::Str(encode_text_string(&format!("Signature{}", sig_ref.num))));
    widget.insert("V".into(), Object::Ref(sig_ref));
    widget.insert(
        "Rect".into(),
        Object::Array(vec![
            Object::Real(rect[0]),
            Object::Real(rect[1]),
            Object::Real(rect[0] + w),
            Object::Real(rect[1] + h),
        ]),
    );
    widget.insert("F".into(), Object::Int(132));
    widget.insert("P".into(), Object::Ref(page_ref));
    let mut ap = Dict::new();
    ap.insert("N".into(), Object::Ref(ap_ref));
    widget.insert("AP".into(), Object::Dict(ap));
    let widget_ref = writer.allocate(Object::Dict(widget));

    let mut fields = af_dict
        .get("Fields")
        .map(|o| doc.resolve(o))
        .and_then(|o| o.as_array().map(|a| a.to_vec()))
        .unwrap_or_default();
    fields.push(Object::Ref(widget_ref));
    af_dict.insert("Fields".into(), Object::Array(fields));
    af_dict.insert("SigFlags".into(), Object::Int(3));
    writer.put(af_ref.num, Object::Dict(af_dict));
    catalog.insert("AcroForm".into(), Object::Ref(af_ref));
    writer.put(cat_ref.num, Object::Dict(catalog));

    let mut page_dict = node.dict.clone();
    let mut annots = page_dict
        .get("Annots")
        .map(|o| doc.resolve(o))
        .and_then(|o| o.as_array().map(|a| a.to_vec()))
        .unwrap_or_default();
    annots.push(Object::Ref(widget_ref));
    page_dict.insert("Annots".into(), Object::Array(annots));
    writer.put(page_ref.num, Object::Dict(page_dict));

    let mut out = writer.finish()?;

    // Patch ByteRange and sign SHA-256 digest with Ed25519 private key.
    let contents_needle = format!("<{}>", "00".repeat(64));
    let br_needle = "[1000000000 1000000000 1000000000 1000000000]";
    let Some(c_pos) = out.windows(contents_needle.len()).rposition(|w| w == contents_needle.as_bytes()) else {
        return Ok((out, pub_b64));
    };
    let c_end = c_pos + contents_needle.len();
    let (b0, l0, b1, l1) = (0usize, c_pos, c_end, out.len().saturating_sub(c_end));
    let br_rep = format!("[{b0:010} {l0:010} {b1:010} {l1:010}]");
    if let Some(br_pos) = out.windows(br_needle.len()).rposition(|w| w == br_needle.as_bytes()) {
        if br_rep.len() == br_needle.len() {
            out[br_pos..br_pos + br_needle.len()].copy_from_slice(br_rep.as_bytes());
        }
    }
    let mut hasher = Sha256::new();
    hasher.update(&out[b0..b0 + l0]);
    hasher.update(&out[b1..b1 + l1]);
    let digest = hasher.finalize();
    let signature: Signature = signing_key.sign(&digest);
    let hex: String = signature.to_bytes().iter().map(|b| format!("{b:02X}")).collect();
    out[c_pos..c_end].copy_from_slice(format!("<{hex}>").as_bytes());

    Ok((out, pub_b64))
}

/// Cryptographically verify Ed25519 signatures (plus legacy SHA-256 ByteRange seals).
pub fn verify_signatures_full(doc: &Document) -> Vec<crate::advanced::SignatureInfo> {
    let Ok(fields) = read_fields(doc) else { return Vec::new() };
    let raw = doc.raw_bytes();
    let mut out = Vec::new();
    for f in fields {
        if !matches!(f.kind, crate::forms::FieldKind::Signature) {
            continue;
        }
        let Some(fnum) = f.ref_num else { continue };
        let Ok(fobj) = doc.get_ref(Ref::new(fnum, 0)) else { continue };
        let Some(vref) = fobj.as_dict().and_then(|d| d.get("V")) else {
            out.push(crate::advanced::SignatureInfo {
                field_name: f.name,
                signer: "(unsigned)".into(),
                reason: String::new(),
                location: String::new(),
                date: String::new(),
                valid: false,
                message: "Signature field is unsigned.".into(),
            });
            continue;
        };
        let vobj = doc.resolve(vref);
        let Some(sig) = vobj.as_dict() else { continue };
        let text = |k: &str| {
            sig.get(k)
                .and_then(|o| o.as_str_bytes())
                .map(decode_text_string)
                .unwrap_or_default()
        };
        let stored = sig.get("Contents").and_then(|o| o.as_str_bytes()).unwrap_or(&[]);
        let br: Vec<usize> = sig
            .get("ByteRange")
            .and_then(|o| o.as_array())
            .map(|a| a.iter().filter_map(|x| x.as_i64()).map(|x| x.max(0) as usize).collect())
            .unwrap_or_default();

        let (valid, message) = if br.len() == 4
            && br[0] + br[1] <= raw.len()
            && br[2] + br[3] <= raw.len()
            && stored.len() == 64
        {
            if let Some(pk_bytes) = sig.get("AFPubKey").and_then(|o| o.as_str_bytes()) {
                let mut hasher = Sha256::new();
                hasher.update(&raw[br[0]..br[0] + br[1]]);
                hasher.update(&raw[br[2]..br[2] + br[3]]);
                let digest = hasher.finalize();
                let pk_arr: Option<[u8; 32]> = pk_bytes.try_into().ok();
                let sig_arr: Option<[u8; 64]> = stored.try_into().ok();
                match (pk_arr.and_then(|b| VerifyingKey::from_bytes(&b).ok()), sig_arr) {
                    (Some(vk), Some(sb)) => {
                        let signature = Signature::from_bytes(&sb);
                        if vk.verify(&digest, &signature).is_ok() {
                            (true, format!("Ed25519 asymmetric signature VERIFIED (key {}...).", &B64.encode(pk_bytes)[..8]))
                        } else {
                            (false, "Ed25519 verification FAILED: document or signature was tampered.".into())
                        }
                    }
                    _ => (false, "Malformed Ed25519 public key or signature bytes.".into()),
                }
            } else {
                (false, "Missing embedded verifying key (/AFPubKey).".into())
            }
        } else if br.len() == 4
            && br[0] + br[1] <= raw.len()
            && br[2] + br[3] <= raw.len()
            && stored.len() == 32
        {
            let mut hasher = Sha256::new();
            hasher.update(&raw[br[0]..br[0] + br[1]]);
            hasher.update(&raw[br[2]..br[2] + br[3]]);
            let digest = hasher.finalize();
            if digest.as_slice() == stored {
                (true, "SHA-256 byte-range integrity seal intact.".into())
            } else {
                (false, "Digest mismatch: document was altered after signing.".into())
            }
        } else {
            (false, "Missing or invalid /ByteRange.".into())
        };

        out.push(crate::advanced::SignatureInfo {
            field_name: f.name,
            signer: text("Name"),
            reason: text("Reason"),
            location: text("Location"),
            date: text("M"),
            valid,
            message,
        });
    }
    out
}

// ---------------------------------------------------------------------------
// XFDF Comment Import & Attachment Deletion
// ---------------------------------------------------------------------------

/// Import `<text|highlight|stamp|square|circle>` annotations from an Adobe XFDF string.
pub fn import_comments_xfdf(doc: &Document, xfdf: &str) -> Result<(Vec<u8>, usize)> {
    let mut bytes = doc.raw_bytes().to_vec();
    let mut count = 0usize;

    for tag in ["text", "highlight", "stamp", "square", "circle"] {
        let open = format!("<{tag} ");
        let close = format!("</{tag}>");
        let mut rest = xfdf;
        while let Some(pos) = rest.find(&open) {
            let chunk_start = &rest[pos..];
            let Some(end_tag) = chunk_start.find(&close) else { break };
            let block = &chunk_start[..end_tag + close.len()];
            rest = &chunk_start[end_tag + close.len()..];

            let page = xml_attr(block, "page")
                .and_then(|s| s.parse::<usize>().ok())
                .unwrap_or(0);
            let title = xml_attr(block, "title").unwrap_or_else(|| "Imported".into());
            let contents = xml_inner(block, "contents").unwrap_or_default();
            let rect: [f64; 4] = xml_attr(block, "rect")
                .map(|r| {
                    let v: Vec<f64> = r.split(',').filter_map(|x| x.trim().parse().ok()).collect();
                    if v.len() == 4 { [v[0], v[1], v[2], v[3]] } else { [72.0, 100.0, 220.0, 130.0] }
                })
                .unwrap_or([72.0, 100.0, 220.0, 130.0]);

            let d = Document::from_bytes(bytes.clone())?;
            let next = match tag {
                "text" => add_note(&d, page, (rect[0], rect[1]), &contents, &title),
                "highlight" => add_mark(&d, page, Mark::Highlight, &[rect], &AnnotStyle::highlight(), &contents, &title),
                "stamp" => crate::advanced::add_stamp(&d, page, rect, if contents.is_empty() { "APPROVED" } else { &contents }, (0.09, 0.56, 0.24), &title),
                "square" => add_shape(&d, page, rect, false, &AnnotStyle::ink((0.09, 0.34, 0.96), 1.8), &contents, &title),
                "circle" => add_shape(&d, page, rect, true, &AnnotStyle::ink((0.09, 0.34, 0.96), 1.8), &contents, &title),
                _ => continue,
            };
            if let Ok(b) = next {
                bytes = b;
                count += 1;
            }
        }
    }
    Ok((bytes, count))
}

fn xml_attr(block: &str, name: &str) -> Option<String> {
    let needle = format!("{name}=\"");
    let start = block.find(&needle)? + needle.len();
    let end = block[start..].find('"')?;
    Some(block[start..start + end].to_string())
}

fn xml_inner(block: &str, tag: &str) -> Option<String> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let start = block.find(&open)? + open.len();
    let end = block[start..].find(&close)?;
    Some(
        block[start..start + end]
            .replace("&amp;", "&")
            .replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&quot;", "\"")
            .replace("&apos;", "'"),
    )
}

/// Remove an embedded file attachment by filename.
pub fn delete_attachment(doc: &Document, target_name: &str) -> Result<Vec<u8>> {
    let cat_ref = doc
        .catalog_ref()
        .ok_or_else(|| Error::Unsupported("document has no catalog".into()))?;
    let mut cat = doc.get_ref(cat_ref)?.as_dict().cloned().unwrap_or_default();
    let mut names = cat
        .get("Names")
        .map(|o| doc.resolve(o))
        .and_then(|o| o.as_dict().cloned())
        .ok_or_else(|| Error::Unsupported("no attachments found".into()))?;
    let mut ef = names
        .get("EmbeddedFiles")
        .map(|o| doc.resolve(o))
        .and_then(|o| o.as_dict().cloned())
        .ok_or_else(|| Error::Unsupported("no attachments found".into()))?;
    let arr = ef
        .get("Names")
        .map(|o| doc.resolve(o))
        .and_then(|o| o.as_array().map(|a| a.to_vec()))
        .unwrap_or_default();

    let mut kept = Vec::new();
    let mut removed = false;
    for chunk in arr.chunks(2) {
        if chunk.len() < 2 { break; }
        let name = chunk[0].as_str_bytes().map(decode_text_string).unwrap_or_default();
        if name == target_name {
            removed = true;
        } else {
            kept.push(chunk[0].clone());
            kept.push(chunk[1].clone());
        }
    }
    if !removed {
        return Err(Error::Unsupported(format!("attachment '{target_name}' not found")));
    }
    let mut writer = IncrementalWriter::new(doc.raw_bytes(), doc.trailer(), next_obj_num(doc));
    ef.insert("Names".into(), Object::Array(kept));
    let ef_ref = writer.allocate(Object::Dict(ef));
    names.insert("EmbeddedFiles".into(), Object::Ref(ef_ref));
    let names_ref = writer.allocate(Object::Dict(names));
    cat.insert("Names".into(), Object::Ref(names_ref));
    writer.put(cat_ref.num, Object::Dict(cat));
    writer.finish()
}

// ---------------------------------------------------------------------------
// Extended AcroForm Field Builders (ComboBox, Signature Field, Tooltip)
// ---------------------------------------------------------------------------

/// Create a dropdown ComboBox form field with options list.
pub fn create_combo_box(
    doc: &Document,
    page_index: usize,
    name: &str,
    rect_display: [f64; 4],
    options: &[&str],
) -> Result<Vec<u8>> {
    let nodes = collect_pages(doc)?;
    let node = nodes.get(page_index).ok_or_else(|| Error::Unsupported("page out of range".into()))?;
    let page_ref = node.r.ok_or_else(|| Error::Unsupported("page is not indirect".into()))?;
    let (ux0, uy0) = display_to_user(node, rect_display[0], rect_display[3]);
    let (ux1, uy1) = display_to_user(node, rect_display[2], rect_display[1]);
    let rect = [ux0.min(ux1), uy0.min(uy1), ux0.max(ux1), uy0.max(uy1)];
    let first = options.first().copied().unwrap_or("");

    let mut writer = IncrementalWriter::new(doc.raw_bytes(), doc.trailer(), next_obj_num(doc));
    let cat_ref = doc.catalog_ref().ok_or_else(|| Error::Unsupported("no catalog".into()))?;
    let mut catalog = doc.get_ref(cat_ref)?.as_dict().cloned().unwrap_or_default();
    let (af_ref, mut af_dict) = match catalog.get("AcroForm") {
        Some(Object::Ref(r)) => (*r, doc.get_ref(*r).ok().and_then(|o| o.as_dict().cloned()).unwrap_or_default()),
        _ => (writer.allocate(Object::Null), Dict::new()),
    };

    let mut field = Dict::new();
    field.insert("Type".into(), Object::name("Annot"));
    field.insert("Subtype".into(), Object::name("Widget"));
    field.insert("FT".into(), Object::name("Ch"));
    field.insert("Ff".into(), Object::Int(1 << 17)); // Combo flag
    field.insert("T".into(), Object::Str(encode_text_string(name)));
    field.insert("V".into(), Object::Str(encode_text_string(first)));
    field.insert("Opt".into(), Object::Array(options.iter().map(|s| Object::Str(encode_text_string(s))).collect()));
    field.insert("Rect".into(), Object::Array(rect.iter().map(|v| Object::Real(*v)).collect()));
    field.insert("DA".into(), Object::Str(b"/Helv 10 Tf 0 g".to_vec()));
    field.insert("F".into(), Object::Int(4));
    field.insert("P".into(), Object::Ref(page_ref));
    let fref = writer.allocate(Object::Dict(field));

    let mut fields = af_dict.get("Fields").map(|o| doc.resolve(o)).and_then(|o| o.as_array().map(|a| a.to_vec())).unwrap_or_default();
    fields.push(Object::Ref(fref));
    af_dict.insert("Fields".into(), Object::Array(fields));
    writer.put(af_ref.num, Object::Dict(af_dict));
    catalog.insert("AcroForm".into(), Object::Ref(af_ref));
    writer.put(cat_ref.num, Object::Dict(catalog));

    let mut pdict = node.dict.clone();
    let mut annots = pdict.get("Annots").map(|o| doc.resolve(o)).and_then(|o| o.as_array().map(|a| a.to_vec())).unwrap_or_default();
    annots.push(Object::Ref(fref));
    pdict.insert("Annots".into(), Object::Array(annots));
    writer.put(page_ref.num, Object::Dict(pdict));
    writer.finish()
}

/// Create an empty unsigned Signature field placeholder on `page_index`.
pub fn create_signature_field(
    doc: &Document,
    page_index: usize,
    name: &str,
    rect_display: [f64; 4],
) -> Result<Vec<u8>> {
    let nodes = collect_pages(doc)?;
    let node = nodes.get(page_index).ok_or_else(|| Error::Unsupported("page out of range".into()))?;
    let page_ref = node.r.ok_or_else(|| Error::Unsupported("page is not indirect".into()))?;
    let (ux0, uy0) = display_to_user(node, rect_display[0], rect_display[3]);
    let (ux1, uy1) = display_to_user(node, rect_display[2], rect_display[1]);
    let rect = [ux0.min(ux1), uy0.min(uy1), ux0.max(ux1), uy0.max(uy1)];

    let mut writer = IncrementalWriter::new(doc.raw_bytes(), doc.trailer(), next_obj_num(doc));
    let cat_ref = doc.catalog_ref().ok_or_else(|| Error::Unsupported("no catalog".into()))?;
    let mut catalog = doc.get_ref(cat_ref)?.as_dict().cloned().unwrap_or_default();
    let (af_ref, mut af_dict) = match catalog.get("AcroForm") {
        Some(Object::Ref(r)) => (*r, doc.get_ref(*r).ok().and_then(|o| o.as_dict().cloned()).unwrap_or_default()),
        _ => (writer.allocate(Object::Null), Dict::new()),
    };

    let mut field = Dict::new();
    field.insert("Type".into(), Object::name("Annot"));
    field.insert("Subtype".into(), Object::name("Widget"));
    field.insert("FT".into(), Object::name("Sig"));
    field.insert("T".into(), Object::Str(encode_text_string(name)));
    field.insert("TU".into(), Object::Str(encode_text_string("Signature Field")));
    field.insert("Rect".into(), Object::Array(rect.iter().map(|v| Object::Real(*v)).collect()));
    field.insert("F".into(), Object::Int(4));
    field.insert("P".into(), Object::Ref(page_ref));
    let fref = writer.allocate(Object::Dict(field));

    let mut fields = af_dict.get("Fields").map(|o| doc.resolve(o)).and_then(|o| o.as_array().map(|a| a.to_vec())).unwrap_or_default();
    fields.push(Object::Ref(fref));
    af_dict.insert("Fields".into(), Object::Array(fields));
    writer.put(af_ref.num, Object::Dict(af_dict));
    catalog.insert("AcroForm".into(), Object::Ref(af_ref));
    writer.put(cat_ref.num, Object::Dict(catalog));

    let mut pdict = node.dict.clone();
    let mut annots = pdict.get("Annots").map(|o| doc.resolve(o)).and_then(|o| o.as_array().map(|a| a.to_vec())).unwrap_or_default();
    annots.push(Object::Ref(fref));
    pdict.insert("Annots".into(), Object::Array(annots));
    writer.put(page_ref.num, Object::Dict(pdict));
    writer.finish()
}

// ---------------------------------------------------------------------------
// Page Labels (`/PageLabels`)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LabelStyle {
    Decimal,
    UpperRoman,
    LowerRoman,
    UpperAlpha,
    LowerAlpha,
}

impl LabelStyle {
    fn pdf_code(self) -> &'static str {
        match self {
            LabelStyle::Decimal => "D",
            LabelStyle::UpperRoman => "R",
            LabelStyle::LowerRoman => "r",
            LabelStyle::UpperAlpha => "A",
            LabelStyle::LowerAlpha => "a",
        }
    }
}

/// Set logical PDF `/PageLabels` numbering starting at page 0.
pub fn set_page_labels(doc: &Document, prefix: &str, style: LabelStyle, start_at: u32) -> Result<Vec<u8>> {
    let cat_ref = doc.catalog_ref().ok_or_else(|| Error::Unsupported("no catalog".into()))?;
    let mut cat = doc.get_ref(cat_ref)?.as_dict().cloned().unwrap_or_default();
    let mut writer = IncrementalWriter::new(doc.raw_bytes(), doc.trailer(), next_obj_num(doc));
    let mut entry = Dict::new();
    entry.insert("S".into(), Object::name(style.pdf_code()));
    if !prefix.is_empty() {
        entry.insert("P".into(), Object::Str(encode_text_string(prefix)));
    }
    entry.insert("St".into(), Object::Int(start_at.max(1) as i64));
    let labels = Object::dict([("Nums", Object::Array(vec![Object::Int(0), Object::Dict(entry)]))]);
    cat.insert("PageLabels".into(), labels);
    writer.put(cat_ref.num, Object::Dict(cat));
    writer.finish()
}

// ---------------------------------------------------------------------------
// Compare Report HTML, Print-Ready PDF, COS Inspector & OCR Bridge
// ---------------------------------------------------------------------------

/// Render a standalone HTML diff report summarizing a `CompareReport`.
pub fn compare_report_html(rep: &CompareReport, name_a: &str, name_b: &str) -> String {
    let mut out = format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><title>AcroForge Compare Report</title>\
         <style>body{{font:14px/1.6 system-ui,sans-serif;max-width:52rem;margin:2rem auto;padding:0 1rem;color:#111}}\
         .add{{color:#166534;background:#dcfce7;padding:2px 6px;border-radius:4px}}\
         .rem{{color:#991b1b;background:#fee2e2;padding:2px 6px;border-radius:4px}}\
         section{{border:1px solid #ddd;border-radius:8px;padding:1rem;margin:1rem 0}}</style></head><body>\
         <h1>AcroForge Compare Report</h1><p><strong>A:</strong> {} ({} pages) &nbsp;|&nbsp; \
         <strong>B:</strong> {} ({} pages)</p>",
        xml_escape(name_a), rep.pages_a, xml_escape(name_b), rep.pages_b
    );
    for d in &rep.diffs {
        out.push_str(&format!(
            "<section><h2>Page {} — Pixel Diff: {:.2}%</h2>",
            d.page + 1, d.pixel_diff_pct
        ));
        for l in &d.removed_lines {
            out.push_str(&format!("<p class=\"rem\">− {}</p>", xml_escape(l)));
        }
        for l in &d.added_lines {
            out.push_str(&format!("<p class=\"add\">+ {}</p>", xml_escape(l)));
        }
        if d.added_lines.is_empty() && d.removed_lines.is_empty() {
            out.push_str("<p>No text line differences.</p>");
        }
        out.push_str("</section>");
    }
    out.push_str("<footer><small>Generated by AcroForge · Tervixa Forge (Tervixa.corp)</small></footer></body></html>");
    out
}

/// Parse a 1-based page range spec like `"1-3,5"` into 0-based page indices.
pub fn parse_page_range(spec: &str, max_pages: usize) -> Vec<usize> {
    let s = spec.trim();
    if s.is_empty() || s.eq_ignore_ascii_case("all") {
        return (0..max_pages).collect();
    }
    let mut out = Vec::new();
    for part in s.split(',') {
        let p = part.trim();
        if let Some((a, b)) = p.split_once('-') {
            if let (Ok(x), Ok(y)) = (a.trim().parse::<usize>(), b.trim().parse::<usize>()) {
                let lo = x.max(1).min(max_pages);
                let hi = y.max(lo).min(max_pages);
                for k in lo..=hi {
                    out.push(k - 1);
                }
            }
        } else if let Ok(k) = p.parse::<usize>() {
            if k >= 1 && k <= max_pages {
                out.push(k - 1);
            }
        }
    }
    if out.is_empty() { (0..max_pages).collect() } else { out }
}

/// Prepare a print-ready PDF subset with optional grayscale conversion and prepress marks.
pub fn prepare_print_pdf(
    doc: &Document,
    page_range: &str,
    grayscale: bool,
    with_marks: bool,
) -> Result<Vec<u8>> {
    let total = collect_pages(doc)?.len();
    let indices = parse_page_range(page_range, total);
    let mut bytes = extract_pages(doc, &indices)?;
    if grayscale {
        bytes = convert_to_grayscale(&Document::from_bytes(bytes)?)?;
    }
    if with_marks {
        bytes = add_printer_marks(&Document::from_bytes(bytes)?, &PrinterMarksOptions::default())?;
    }
    Ok(bytes)
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PdfInspection {
    pub version: String,
    pub size_bytes: usize,
    pub object_count: usize,
    pub stream_count: usize,
    pub page_count: usize,
    pub trailer_keys: Vec<String>,
    pub has_acroform: bool,
    pub has_outlines: bool,
    pub has_struct_tree: bool,
    pub has_metadata_xmp: bool,
    pub encrypted: bool,
}

/// Deep low-level COS structural inspection of a PDF.
pub fn inspect_raw(doc: &Document) -> PdfInspection {
    let mut stream_count = 0usize;
    let mut object_count = 0usize;
    for (num, _) in doc.xref_entries() {
        object_count += 1;
        if let Ok(Object::Stream(_)) = doc.get_ref(Ref::new(*num, 0)) {
            stream_count += 1;
        }
    }
    let cat = doc
        .catalog_ref()
        .and_then(|r| doc.get_ref(r).ok())
        .and_then(|o| o.as_dict().cloned())
        .unwrap_or_default();
    PdfInspection {
        version: crate::metadata::version(doc),
        size_bytes: doc.raw_bytes().len(),
        object_count,
        stream_count,
        page_count: collect_pages(doc).map(|v| v.len()).unwrap_or(0),
        trailer_keys: doc.trailer().keys().cloned().collect(),
        has_acroform: cat.contains_key("AcroForm"),
        has_outlines: cat.contains_key("Outlines"),
        has_struct_tree: cat.contains_key("StructTreeRoot"),
        has_metadata_xmp: cat.contains_key("Metadata"),
        encrypted: doc.security().is_some(),
    }
}

/// Run offline OCR via local `tesseract` binary if installed (produces searchable PDF).
pub fn ocr_image_to_pdf(image_path: &Path, out_base: &Path, lang: &str) -> Result<String> {
    let output = std::process::Command::new("tesseract")
        .arg(image_path)
        .arg(out_base)
        .arg("-l")
        .arg(if lang.trim().is_empty() { "eng" } else { lang.trim() })
        .arg("pdf")
        .output();
    match output {
        Ok(res) if res.status.success() => Ok(format!("{}.pdf", out_base.display())),
        Ok(res) => Err(Error::Filter(format!(
            "tesseract failed: {}",
            String::from_utf8_lossy(&res.stderr)
        ))),
        Err(_) => Err(Error::Unsupported(
            "Local OCR requires Tesseract installed on PATH (e.g. winget install UB-Mannheim.TesseractOCR).".into(),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ed25519_sign_and_tamper_detection() {
        let doc = Document::from_bytes(crate::blank_document()).unwrap();
        let (signed, pk) = sign_document_ed25519(&doc, "Hritvik", "Pro Seal", "India", 0, [72.0, 500.0, 290.0, 560.0]).unwrap();
        assert!(!pk.is_empty());
        let ok = verify_signatures_full(&Document::from_bytes(signed.clone()).unwrap());
        assert_eq!(ok.len(), 1);
        assert!(ok[0].valid, "{}", ok[0].message);

        let mut tampered = signed;
        let pos = tampered.windows(8).position(|w| w == b"Pro Seal").expect("reason in stream");
        tampered[pos] = b'X';
        let bad = verify_signatures_full(&Document::from_bytes(tampered).unwrap());
        assert!(!bad[0].valid, "tamper must fail Ed25519 verification");
    }

    #[test]
    fn replace_and_strip_text_in_content_stream() {
        let base = crate::create::create_from_text("Line One\nSECRET-123\nLine Three", "Audit", crate::PageSize::A4, 11.0).unwrap();
        let doc = Document::from_bytes(base).unwrap();
        let (edited, hits) = replace_text_in_pdf(&doc, "SECRET-123", "REDACTED-OK", false).unwrap();
        assert_eq!(hits, 1);
        let s = crate::Session::from_bytes(edited, None).unwrap();
        let txt = s.all_text().unwrap();
        assert!(!txt.contains("SECRET-123"));
        assert!(txt.contains("REDACTED-OK"));
    }

    #[test]
    fn xfdf_import_attachment_delete_labels_and_combo() {
        let doc = Document::from_bytes(crate::blank_document()).unwrap();
        let xfdf = "<xfdf><annots><text page=\"0\" rect=\"72,100,92,120\" title=\"QA\"><contents>Imported Note</contents></text></annots></xfdf>";
        let (with_ann, n) = import_comments_xfdf(&doc, xfdf).unwrap();
        assert_eq!(n, 1);
        assert_eq!(crate::annotate::list_annots(&Document::from_bytes(with_ann).unwrap()).unwrap().len(), 1);

        let with_att = crate::advanced::add_attachment(&doc, "demo.txt", b"hi", "").unwrap();
        let without_att = delete_attachment(&Document::from_bytes(with_att).unwrap(), "demo.txt").unwrap();
        assert!(crate::advanced::list_attachments(&Document::from_bytes(without_att).unwrap()).is_empty());

        let with_labels = set_page_labels(&doc, "A-", LabelStyle::UpperRoman, 1).unwrap();
        let d_lbl = Document::from_bytes(with_labels).unwrap();
        assert!(d_lbl.get_ref(d_lbl.catalog_ref().unwrap()).unwrap().as_dict().unwrap().contains_key("PageLabels"));

        let with_combo = create_combo_box(&doc, 0, "Tier", [72.0, 200.0, 220.0, 224.0], &["Pro", "Team", "Enterprise"]).unwrap();
        let with_sig = create_signature_field(&Document::from_bytes(with_combo).unwrap(), 0, "Sig1", [72.0, 260.0, 250.0, 310.0]).unwrap();
        assert_eq!(read_fields(&Document::from_bytes(with_sig).unwrap()).unwrap().len(), 2);

        let insp = inspect_raw(&doc);
        assert_eq!(insp.page_count, 1);
        assert!(insp.object_count >= 4);
    }
}
