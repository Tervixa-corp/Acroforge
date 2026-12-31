//! Advanced Adobe Acrobat Pro-class capabilities for AcroForge:
//! - True permanent redaction (content burn + full non-incremental rewrite + metadata scrub)
//! - Stamps & XFDF comment import/export
//! - Fillable AcroForm field creation, reset, CSV & XFDF export/import
//! - Embedded file attachments (list, add, extract, delete)
//! - Font, image, layer (OCG), and structure-tag inspection
//! - Digital signatures (`/ByteRange` + SHA-256 digest + visual seal + tamper verification)
//! - Accessibility audit & auto-tagging remediation
//! - Print production preflight, grayscale conversion, hairline fix & output preview
//! - Document comparison (text diff + visual pixel diff image)
//! - PDF Optimizer (object garbage collection + Flate stream compression)
//! - Precision measurement tools (distance, perimeter, area)

use std::collections::{BTreeMap, HashSet};
use std::io::Write;

use acroforge_cos::{
    decode_stream, decode_text_string, encode_text_string, import_object, reachable, Dict,
    Document, Error, IncrementalWriter, Object, PdfBuilder, Ref, Result, Stream,
};
use acroforge_ops::{collect_pages, display_to_user, next_obj_num, page_content_bytes, pdf_escape_ascii, rect_of};
use flate2::write::ZlibEncoder;
use flate2::Compression;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::export_extra::xml_escape;
use crate::forms::{read_fields, set_field};
use crate::metadata::{self, now_pdf_date};
use crate::search::{find_all, items_to_text};
use crate::session::Session;

// ---------------------------------------------------------------------------
// Redaction (permanent)
// ---------------------------------------------------------------------------

/// Mark a display-space rectangle for redaction (shown as a red-outlined box until applied).
pub fn mark_redaction(
    doc: &Document,
    page_index: usize,
    rect_display: [f64; 4],
    reason: &str,
    author: &str,
) -> Result<Vec<u8>> {
    let nodes = collect_pages(doc)?;
    let node = nodes
        .get(page_index)
        .ok_or_else(|| Error::Unsupported(format!("page {page_index} does not exist")))?;
    let page_ref = node
        .r
        .ok_or_else(|| Error::Unsupported("page is not indirect".into()))?;
    let (ux0, uy0) = display_to_user(node, rect_display[0], rect_display[3]);
    let (ux1, uy1) = display_to_user(node, rect_display[2], rect_display[1]);
    let rect = [ux0.min(ux1), uy0.min(uy1), ux0.max(ux1), uy0.max(uy1)];
    let w = (rect[2] - rect[0]).abs().max(2.0);
    let h = (rect[3] - rect[1]).abs().max(2.0);

    let ap_body = format!("q 0.90 0.10 0.10 RG 1.2 w 0.5 0.5 {:.2} {:.2} re S Q\n", w - 1.0, h - 1.0);
    let mut ap_dict = Dict::new();
    ap_dict.insert("Type".into(), Object::name("XObject"));
    ap_dict.insert("Subtype".into(), Object::name("Form"));
    ap_dict.insert(
        "BBox".into(),
        Object::Array(vec![Object::Int(0), Object::Int(0), Object::Real(w), Object::Real(h)]),
    );

    let mut writer = crate::metadata::incremental_writer(doc);
    let ap_ref = writer.allocate(Object::Stream(Stream::new(ap_dict, ap_body.into_bytes())));

    let mut annot = Dict::new();
    annot.insert("Type".into(), Object::name("Annot"));
    annot.insert("Subtype".into(), Object::name("Redact"));
    annot.insert(
        "Rect".into(),
        Object::Array(rect.iter().map(|v| Object::Real(*v)).collect()),
    );
    annot.insert(
        "IC".into(),
        Object::Array(vec![Object::Int(0), Object::Int(0), Object::Int(0)]),
    );
    annot.insert(
        "C".into(),
        Object::Array(vec![Object::Real(0.9), Object::Real(0.1), Object::Real(0.1)]),
    );
    annot.insert("Contents".into(), Object::Str(encode_text_string(reason)));
    annot.insert("T".into(), Object::Str(encode_text_string(author)));
    annot.insert("F".into(), Object::Int(4));
    let mut ap = Dict::new();
    ap.insert("N".into(), Object::Ref(ap_ref));
    annot.insert("AP".into(), Object::Dict(ap));
    let annot_ref = writer.allocate(Object::Dict(annot));

    let mut page_dict = node.dict.clone();
    let mut annots = page_dict
        .get("Annots")
        .map(|o| doc.resolve(o))
        .and_then(|o| o.as_array().map(|a| a.to_vec()))
        .unwrap_or_default();
    annots.push(Object::Ref(annot_ref));
    page_dict.insert("Annots".into(), Object::Array(annots));
    writer.put(page_ref.num, Object::Dict(page_dict));
    writer.finish()
}

/// Apply all pending `/Redact` annotations permanently via full non-incremental rewrite.
///
/// Optionally scrubs `/Info` metadata and `/Catalog /Metadata` XMP stream so hidden
/// author/title properties do not leak. Returns `(pdf_bytes, redaction_count)`.
pub fn apply_redactions(doc: &Document, scrub_metadata: bool) -> Result<(Vec<u8>, usize)> {
    apply_redactions_inner(doc, scrub_metadata, None)
}

fn apply_redactions_inner(
    doc: &Document,
    scrub_metadata: bool,
    exact_needle: Option<(&str, bool)>,
) -> Result<(Vec<u8>, usize)> {
    if doc.security().is_some() {
        return Err(Error::Unsupported(
            "redaction of encrypted PDFs is not supported yet; remove protection first".into(),
        ));
    }
    let nodes = collect_pages(doc)?;
    let mut rects_per_page: BTreeMap<usize, Vec<[f64; 4]>> = BTreeMap::new();
    let mut total = 0usize;

    for (idx, node) in nodes.iter().enumerate() {
        for entry in node.annots() {
            let d = doc.resolve(&entry);
            let Some(dict) = d.as_dict() else { continue };
            if dict.get("Subtype").and_then(|o| o.as_name()) == Some("Redact") {
                if let Some(r) = dict.get("Rect").and_then(rect_of) {
                    rects_per_page.entry(idx).or_default().push(r);
                    total += 1;
                }
            }
        }
    }

    if total == 0 {
        return Err(Error::Unsupported("no redaction marks found on document".into()));
    }

    // Refuse redaction over Image or Form XObjects until true pixel/form removal is implemented.
    for (&idx, rects) in &rects_per_page {
        let node = &nodes[idx];
        if let Some(kind) = find_overlapping_xobject(doc, node, rects) {
            return Err(Error::Unsupported(format!(
                "redaction on page {} overlaps a {kind} XObject; remove or reject {kind} content before redacting",
                idx + 1
            )));
        }
    }

    // Step 1: Collect literal text targets from `/Redact` annotations AND intersecting glyphs
    // using the page's complete inverse crop+rotation transform.
    let session = Session::from_bytes(doc.raw_bytes().to_vec(), None)?;
    let mut text_targets_per_page: BTreeMap<usize, Vec<String>> = BTreeMap::new();
    for (idx, node) in nodes.iter().enumerate() {
        for entry in node.annots() {
            let d = doc.resolve(&entry);
            let Some(dict) = d.as_dict() else { continue };
            if dict.get("Subtype").and_then(|o| o.as_name()) == Some("Redact") {
                if let Some(t) = dict
                    .get("AFRedactText")
                    .and_then(|o| o.as_str_bytes())
                    .map(decode_text_string)
                {
                    if !t.trim().is_empty() {
                        text_targets_per_page.entry(idx).or_default().push(t);
                    }
                }
            }
        }
    }
    if exact_needle.is_none() {
        for (&idx, rects) in &rects_per_page {
            let node = &nodes[idx];
            let items = session.page_text(idx)?;
            if items.is_empty() {
                continue;
            }
            let mut run = String::new();
            let mut prev_pos: Option<(f64, f64, f64)> = None;
            for it in &items {
                let [gx0, gy0_disp, gx1, gy1_disp] = it.bbox();
                let corners = [
                    crate::pro_features::display_point_to_user(node, gx0, gy0_disp),
                    crate::pro_features::display_point_to_user(node, gx1, gy0_disp),
                    crate::pro_features::display_point_to_user(node, gx1, gy1_disp),
                    crate::pro_features::display_point_to_user(node, gx0, gy1_disp),
                ];
                let mut ux0 = f64::INFINITY;
                let mut uy0 = f64::INFINITY;
                let mut ux1 = f64::NEG_INFINITY;
                let mut uy1 = f64::NEG_INFINITY;
                for (cx, cy) in corners {
                    ux0 = ux0.min(cx);
                    uy0 = uy0.min(cy);
                    ux1 = ux1.max(cx);
                    uy1 = uy1.max(cy);
                }
                let hits_box = rects.iter().any(|r| {
                    ux1 >= r[0] - 1.0 && ux0 <= r[2] + 1.0 && uy1 >= r[1] - 1.0 && uy0 <= r[3] + 1.0
                });
                if hits_box {
                    if let Some((py, p_end_x, psize)) = prev_pos {
                        let sz = psize.max(it.size).max(1.0);
                        if (it.y - py).abs() > sz * 0.6 {
                            if !run.trim().is_empty() {
                                text_targets_per_page.entry(idx).or_default().push(std::mem::take(&mut run));
                            } else {
                                run.clear();
                            }
                        } else if it.x - p_end_x > sz * 0.18 {
                            run.push(' ');
                        }
                    }
                    run.push_str(&it.text);
                    prev_pos = Some((it.y, it.end_x, it.size));
                } else if !run.is_empty() {
                    if !run.trim().is_empty() {
                        text_targets_per_page.entry(idx).or_default().push(std::mem::take(&mut run));
                    } else {
                        run.clear();
                    }
                    prev_pos = None;
                }
            }
            if !run.trim().is_empty() {
                text_targets_per_page.entry(idx).or_default().push(run);
            }
        }
    }

    // Step 1b: Strip matched secret text strings directly out of each page's content stream.
    // Fail loudly if covered text could not be removed.
    let mut scrubbed_bytes = doc.raw_bytes().to_vec();
    for (&idx, targets) in &text_targets_per_page {
        let d_cur = Document::from_bytes(scrubbed_bytes.clone())?;
        let (next_bytes, hits) =
            crate::pro_features::strip_texts_from_page_stream(&d_cur, idx, targets)?;
        if hits == 0 {
            return Err(Error::Unsupported(format!(
                "redaction failed on page {}: could not strip covered text from content stream",
                idx + 1
            )));
        }
        scrubbed_bytes = next_bytes;
    }

    // Verify redaction removed the targeted text before overlaying black boxes.
    if let Some((needle, cs)) = exact_needle {
        let verify_session = Session::from_bytes(scrubbed_bytes.clone(), None)?;
        for idx in 0..verify_session.page_count() {
            let txt = items_to_text(&verify_session.page_text(idx)?);
            if !find_all(&txt, needle, cs).is_empty() {
                return Err(Error::Unsupported(format!(
                    "redaction verification failed on page {}: '{needle}' remained after stripping",
                    idx + 1
                )));
            }
        }
    } else if !text_targets_per_page.is_empty() {
        let verify_session = Session::from_bytes(scrubbed_bytes.clone(), None)?;
        let verify_nodes = collect_pages(verify_session.document())?;
        for (&idx, rects) in &rects_per_page {
            if !text_targets_per_page.contains_key(&idx) {
                continue;
            }
            let node = &verify_nodes[idx];
            let remaining_items = verify_session.page_text(idx)?;
            let still_covered = remaining_items.iter().any(|it| {
                let [gx0, gy0_disp, gx1, gy1_disp] = it.bbox();
                let corners = [
                    crate::pro_features::display_point_to_user(node, gx0, gy0_disp),
                    crate::pro_features::display_point_to_user(node, gx1, gy0_disp),
                    crate::pro_features::display_point_to_user(node, gx1, gy1_disp),
                    crate::pro_features::display_point_to_user(node, gx0, gy1_disp),
                ];
                let mut ux0 = f64::INFINITY;
                let mut uy0 = f64::INFINITY;
                let mut ux1 = f64::NEG_INFINITY;
                let mut uy1 = f64::NEG_INFINITY;
                for (cx, cy) in corners {
                    ux0 = ux0.min(cx);
                    uy0 = uy0.min(cy);
                    ux1 = ux1.max(cx);
                    uy1 = uy1.max(cy);
                }
                rects.iter().any(|r| {
                    ux1 >= r[0] - 1.0 && ux0 <= r[2] + 1.0 && uy1 >= r[1] - 1.0 && uy0 <= r[3] + 1.0
                }) && !it.text.trim().is_empty()
            });
            if still_covered {
                return Err(Error::Unsupported(format!(
                    "redaction verification failed on page {}: covered text remained after stripping",
                    idx + 1
                )));
            }
        }
    }

    let scrubbed_doc = Document::from_bytes(scrubbed_bytes)?;
    let nodes = collect_pages(&scrubbed_doc)?;

    // Step 2: Burn opaque black boxes and remove `/Redact` annotations.
    let mut writer = IncrementalWriter::new(scrubbed_doc.raw_bytes(), scrubbed_doc.trailer(), next_obj_num(&scrubbed_doc));
    for (idx, rects) in &rects_per_page {
        let node = &nodes[*idx];
        let Some(page_ref) = node.r else { continue };
        let mut burn = String::from("q\n0 0 0 rg\n");
        for r in rects {
            burn.push_str(&format!(
                "{:.2} {:.2} {:.2} {:.2} re f\n",
                r[0],
                r[1],
                (r[2] - r[0]).max(1.0),
                (r[3] - r[1]).max(1.0)
            ));
        }
        burn.push_str("Q\n");
        let burn_ref = writer.allocate(Object::Stream(Stream::new(Dict::new(), burn.into_bytes())));
        let mut parts = Vec::new();
        match node.dict.get("Contents") {
            Some(Object::Array(arr)) => parts.extend(arr.iter().cloned()),
            Some(Object::Ref(r)) => match scrubbed_doc.get_ref(*r) {
                Ok(Object::Array(arr)) => parts.extend(arr),
                _ => parts.push(Object::Ref(*r)),
            },
            _ => {}
        }
        parts.push(Object::Ref(burn_ref));
        let mut page_dict = node.dict.clone();
        page_dict.insert("Contents".into(), Object::Array(parts));

        let kept: Vec<Object> = node
            .annots()
            .into_iter()
            .filter(|entry| {
                scrubbed_doc
                    .resolve(entry)
                    .as_dict()
                    .and_then(|d| d.get("Subtype"))
                    .and_then(|o| o.as_name())
                    != Some("Redact")
            })
            .collect();
        if kept.is_empty() {
            page_dict.remove("Annots");
        } else {
            page_dict.insert("Annots".into(), Object::Array(kept));
        }
        writer.put(page_ref.num, Object::Dict(page_dict));
    }

    if scrub_metadata {
        if let Some(cat_ref) = scrubbed_doc.catalog_ref() {
            if let Ok(cat_obj) = scrubbed_doc.get_ref(cat_ref) {
                if let Some(mut cat_dict) = cat_obj.as_dict().cloned() {
                    cat_dict.remove("Metadata");
                    writer.put(cat_ref.num, Object::Dict(cat_dict));
                }
            }
        }
    }

    let staged = Document::from_bytes(writer.finish()?)?;

    // Step 3: Full non-incremental rewrite so old revisions/redacted annots/XMP are purged.
    let plan = acroforge_ops::Plan::all(&[&staged])?;
    let mut rebuilt = acroforge_ops::assemble(&[&staged], &plan)?;

    if scrub_metadata {
        let rd = Document::from_bytes(rebuilt)?;
        let empty = metadata::Metadata::default();
        rebuilt = metadata::write(&rd, &empty)?;
        let rd2 = Document::from_bytes(rebuilt)?;
        let clean = optimize_pdf(&rd2)?;
        rebuilt = clean.bytes;
    }

    Ok((rebuilt, total))
}

fn mat_mul(a: [f64; 6], b: [f64; 6]) -> [f64; 6] {
    [
        a[0] * b[0] + a[1] * b[2],
        a[0] * b[1] + a[1] * b[3],
        a[2] * b[0] + a[3] * b[2],
        a[2] * b[1] + a[3] * b[3],
        a[4] * b[0] + a[5] * b[2] + b[4],
        a[4] * b[1] + a[5] * b[3] + b[5],
    ]
}

fn transform_bbox(m: [f64; 6], b: [f64; 4]) -> [f64; 4] {
    let pts = [(b[0], b[1]), (b[2], b[1]), (b[2], b[3]), (b[0], b[3])];
    let mut x0 = f64::INFINITY;
    let mut y0 = f64::INFINITY;
    let mut x1 = f64::NEG_INFINITY;
    let mut y1 = f64::NEG_INFINITY;
    for (x, y) in pts {
        let tx = m[0] * x + m[2] * y + m[4];
        let ty = m[1] * x + m[3] * y + m[5];
        x0 = x0.min(tx);
        y0 = y0.min(ty);
        x1 = x1.max(tx);
        y1 = y1.max(ty);
    }
    [x0, y0, x1, y1]
}

fn find_overlapping_xobject(
    doc: &Document,
    node: &acroforge_ops::PageNode,
    rects: &[[f64; 4]],
) -> Option<&'static str> {
    let xobjs = node
        .effective("Resources")
        .map(|o| doc.resolve(o))
        .and_then(|o| o.as_dict().and_then(|d| d.get("XObject")).map(|x| doc.resolve(x)))
        .and_then(|o| o.as_dict().cloned())?;
    let raw = page_content_bytes(doc, node);
    let tokens = crate::pro_features::lex_content_stream(&raw);
    let mut ctm = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
    let mut stack: Vec<[f64; 6]> = Vec::new();
    let mut ops: Vec<crate::pro_features::ContentToken> = Vec::new();
    let mut dict_depth = 0usize;

    for tok in tokens {
        match tok.kind {
            crate::pro_features::ContentTokenKind::DictStart => dict_depth += 1,
            crate::pro_features::ContentTokenKind::DictEnd => dict_depth = dict_depth.saturating_sub(1),
            crate::pro_features::ContentTokenKind::InlineImage => ops.clear(),
            crate::pro_features::ContentTokenKind::Name
            | crate::pro_features::ContentTokenKind::LiteralStr
            | crate::pro_features::ContentTokenKind::HexStr
                if dict_depth == 0 =>
            {
                ops.push(tok);
            }
            crate::pro_features::ContentTokenKind::Word if dict_depth == 0 => {
                let word = &raw[tok.start..tok.end];
                match word {
                    b"q" => {
                        stack.push(ctm);
                        ops.clear();
                    }
                    b"Q" => {
                        if let Some(prev) = stack.pop() {
                            ctm = prev;
                        }
                        ops.clear();
                    }
                    b"cm" if ops.len() >= 6 => {
                        let start = ops.len() - 6;
                        let mut m = [0.0; 6];
                        let mut ok = true;
                        for k in 0..6 {
                            let s = std::str::from_utf8(&raw[ops[start + k].start..ops[start + k].end]).ok();
                            if let Some(v) = s.and_then(|x| x.parse::<f64>().ok()) {
                                m[k] = v;
                            } else {
                                ok = false;
                            }
                        }
                        if ok {
                            ctm = mat_mul(m, ctm);
                        }
                        ops.clear();
                    }
                    b"Do" if !ops.is_empty() => {
                        let last = ops[ops.len() - 1];
                        if last.kind == crate::pro_features::ContentTokenKind::Name {
                            let name = String::from_utf8_lossy(&raw[last.start + 1..last.end]);
                            if let Some(xobj) = xobjs.get(name.as_ref()).map(|o| doc.resolve(o)) {
                                if let Object::Stream(s) = xobj {
                                    let subtype = s.dict.get("Subtype").and_then(|o| o.as_name());
                                    if let Some((kind, bbox)) = match subtype {
                                        Some("Image") => Some(("Image", [0.0, 0.0, 1.0, 1.0])),
                                        Some("Form") => {
                                            let bb = s.dict.get("BBox").and_then(rect_of).unwrap_or([0.0, 0.0, 1.0, 1.0]);
                                            let fm = s
                                                .dict
                                                .get("Matrix")
                                                .and_then(|o| o.as_array())
                                                .and_then(|a| {
                                                    if a.len() == 6 {
                                                        Some([
                                                            a[0].as_f64()?,
                                                            a[1].as_f64()?,
                                                            a[2].as_f64()?,
                                                            a[3].as_f64()?,
                                                            a[4].as_f64()?,
                                                            a[5].as_f64()?,
                                                        ])
                                                    } else {
                                                        None
                                                    }
                                                })
                                                .unwrap_or([1.0, 0.0, 0.0, 1.0, 0.0, 0.0]);
                                            Some(("Form", transform_bbox(fm, bb)))
                                        }
                                        _ => None,
                                    } {
                                        let placed = transform_bbox(ctm, bbox);
                                        if rects.iter().any(|r| {
                                            placed[2] >= r[0] && placed[0] <= r[2] && placed[3] >= r[1] && placed[1] <= r[3]
                                        }) {
                                            return Some(kind);
                                        }
                                    }
                                }
                            }
                        }
                        ops.clear();
                    }
                    _ => {
                        if let Ok(s) = std::str::from_utf8(word) {
                            if s.parse::<f64>().is_ok() {
                                ops.push(tok);
                                continue;
                            }
                        }
                        ops.clear();
                    }
                }
            }
            _ => {}
        }
    }
    None
}

/// Search for every occurrence of `query`, mark matching glyph boxes, and permanently redact them.
pub fn search_and_redact(
    doc: &Document,
    query: &str,
    case_sensitive: bool,
    scrub_metadata: bool,
    author: &str,
) -> Result<(Vec<u8>, usize)> {
    let needle = query.trim();
    if needle.is_empty() {
        return Err(Error::Unsupported("search term cannot be empty".into()));
    }
    let session = Session::from_bytes(doc.raw_bytes().to_vec(), None)?;
    let mut cur_bytes = doc.raw_bytes().to_vec();
    let mut marked = 0usize;

    for page_idx in 0..session.page_count() {
        let items = session.page_text(page_idx)?;
        if items.is_empty() {
            continue;
        }
        let mut combined = String::new();
        let mut spans: Vec<(usize, usize, [f64; 4])> = Vec::new();
        let mut prev_end_x: Option<(f64, f64, f64)> = None;
        for item in &items {
            if let Some((py, p_end_x, psize)) = prev_end_x {
                let sz = psize.max(item.size).max(1.0);
                if (item.y - py).abs() > sz * 0.6 {
                    combined.push('\n');
                } else if item.x - p_end_x > sz * 0.18 {
                    combined.push(' ');
                }
            }
            let start = combined.len();
            combined.push_str(&item.text);
            let end = combined.len();
            spans.push((start, end, item.bbox()));
            prev_end_x = Some((item.y, item.end_x, item.size));
        }
        let hits = find_all(&combined, needle, case_sensitive);
        for (hs, he) in hits {
            let mut x0 = f64::INFINITY;
            let mut y0 = f64::INFINITY;
            let mut x1 = f64::NEG_INFINITY;
            let mut y1 = f64::NEG_INFINITY;
            for &(ss, se, bb) in &spans {
                if se > hs && ss < he {
                    x0 = x0.min(bb[0]);
                    y0 = y0.min(bb[1]);
                    x1 = x1.max(bb[2]);
                    y1 = y1.max(bb[3]);
                }
            }
            if x0.is_finite() && x1 > x0 {
                let d = Document::from_bytes(cur_bytes)?;
                cur_bytes = mark_redaction(&d, page_idx, [x0, y0, x1, y1], "Search & Redact", author)?;
                marked += 1;
            }
        }
    }

    if marked == 0 {
        return Err(Error::Unsupported(format!("no matches found for '{needle}'")));
    }
    // Strip the exact needle string BEFORE the final non-incremental rewrite so no
    // prior revision retains the unredacted stream bytes.
    let total_pages = collect_pages(&Document::from_bytes(cur_bytes.clone())?)?.len();
    let mut stripped_total = 0usize;
    for p in 0..total_pages {
        let d_p = Document::from_bytes(cur_bytes.clone())?;
        let (next_b, hits) =
            crate::pro_features::strip_texts_from_page_stream(&d_p, p, &[needle.to_string()])?;
        if hits > 0 {
            cur_bytes = next_b;
            stripped_total += hits;
        }
    }
    if stripped_total == 0 {
        return Err(Error::Unsupported(format!(
            "redaction failed: could not strip '{needle}' from page content streams"
        )));
    }
    let d = Document::from_bytes(cur_bytes)?;
    apply_redactions_inner(&d, scrub_metadata, Some((needle, case_sensitive)))
}

// ---------------------------------------------------------------------------
// Stamps & XFDF comment exchange
// ---------------------------------------------------------------------------

/// Stamp a bold framed label (e.g. `APPROVED`, `DRAFT`, `CONFIDENTIAL`, `FINAL`).
pub fn add_stamp(
    doc: &Document,
    page_index: usize,
    rect_display: [f64; 4],
    label: &str,
    color: (f32, f32, f32),
    author: &str,
) -> Result<Vec<u8>> {
    let nodes = collect_pages(doc)?;
    let node = nodes
        .get(page_index)
        .ok_or_else(|| Error::Unsupported(format!("page {page_index} does not exist")))?;
    let page_ref = node
        .r
        .ok_or_else(|| Error::Unsupported("page is not indirect".into()))?;
    let (ux0, uy0) = display_to_user(node, rect_display[0], rect_display[3]);
    let (ux1, uy1) = display_to_user(node, rect_display[2], rect_display[1]);
    let rect = [ux0.min(ux1), uy0.min(uy1), ux0.max(ux1), uy0.max(uy1)];
    let w = (rect[2] - rect[0]).abs().max(80.0);
    let h = (rect[3] - rect[1]).abs().max(26.0);
    let (r, g, b) = color;
    let upper = label.trim().to_uppercase();
    let fs = (h * 0.45).clamp(9.0, 24.0);
    let est_w = upper.chars().count() as f64 * fs * 0.60;
    let tx = ((w - est_w) * 0.5).max(4.0);
    let ty = (h - fs * 0.72) * 0.5;

    let mut writer = crate::metadata::incremental_writer(doc);
    let font_ref = writer.allocate(Object::dict([
        ("Type", Object::name("Font")),
        ("Subtype", Object::name("Type1")),
        ("BaseFont", Object::name("Helvetica-Bold")),
        ("Encoding", Object::name("WinAnsiEncoding")),
    ]));
    let mut fonts = Dict::new();
    fonts.insert("AFSt".into(), Object::Ref(font_ref));
    let mut res = Dict::new();
    res.insert("Font".into(), Object::Dict(fonts));

    let ap_stream = format!(
        "q\n{r:.3} {g:.3} {b:.3} RG\n2 w\n1 1 {:.2} {:.2} re S\n\
         {r:.3} {g:.3} {b:.3} rg\nBT /AFSt {fs:.2} Tf 1 0 0 1 {tx:.2} {ty:.2} Tm ({}) Tj ET\nQ\n",
        w - 2.0,
        h - 2.0,
        pdf_escape_ascii(&upper)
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

    let mut annot = Dict::new();
    annot.insert("Type".into(), Object::name("Annot"));
    annot.insert("Subtype".into(), Object::name("Stamp"));
    annot.insert("Name".into(), Object::Name(acroforge_cos::Name(upper.replace(' ', ""))));
    annot.insert(
        "Rect".into(),
        Object::Array(vec![
            Object::Real(rect[0]),
            Object::Real(rect[1]),
            Object::Real(rect[0] + w),
            Object::Real(rect[1] + h),
        ]),
    );
    annot.insert(
        "C".into(),
        Object::Array(vec![Object::Real(r as f64), Object::Real(g as f64), Object::Real(b as f64)]),
    );
    annot.insert("Contents".into(), Object::Str(encode_text_string(&upper)));
    annot.insert("T".into(), Object::Str(encode_text_string(author)));
    annot.insert("F".into(), Object::Int(4));
    let mut ap = Dict::new();
    ap.insert("N".into(), Object::Ref(ap_ref));
    annot.insert("AP".into(), Object::Dict(ap));
    let annot_ref = writer.allocate(Object::Dict(annot));

    let mut page_dict = node.dict.clone();
    let mut annots = page_dict
        .get("Annots")
        .map(|o| doc.resolve(o))
        .and_then(|o| o.as_array().map(|a| a.to_vec()))
        .unwrap_or_default();
    annots.push(Object::Ref(annot_ref));
    page_dict.insert("Annots".into(), Object::Array(annots));
    writer.put(page_ref.num, Object::Dict(page_dict));
    writer.finish()
}

/// Export all annotations as Adobe-compatible XFDF XML.
pub fn export_comments_xfdf(doc: &Document) -> Result<String> {
    let annots = crate::annotate::list_annots(doc)?;
    let mut out = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <xfdf xmlns=\"http://ns.adobe.com/xfdf/\" xml:space=\"preserve\">\n\
         <annots>\n",
    );
    for a in annots {
        let tag = a.subtype.to_ascii_lowercase();
        out.push_str(&format!(
            "  <{tag} page=\"{}\" rect=\"{:.2},{:.2},{:.2},{:.2}\" title=\"{}\"><contents>{}</contents></{tag}>\n",
            a.page,
            a.rect[0], a.rect[1], a.rect[2], a.rect[3],
            xml_escape(&a.author),
            xml_escape(&a.contents)
        ));
    }
    out.push_str("</annots>\n</xfdf>\n");
    Ok(out)
}

// ---------------------------------------------------------------------------
// AcroForm Field Creation, Reset & Data Exchange
// ---------------------------------------------------------------------------

fn ensure_acroform(
    doc: &Document,
    writer: &mut IncrementalWriter<'_>,
) -> Result<(Ref, Dict, Ref, Dict)> {
    let catalog_ref = doc
        .catalog_ref()
        .ok_or_else(|| Error::Unsupported("document has no catalog".into()))?;
    let catalog = doc
        .get_ref(catalog_ref)?
        .as_dict()
        .cloned()
        .unwrap_or_default();
    let (af_ref, af_dict) = match catalog.get("AcroForm") {
        Some(Object::Ref(r)) => (
            *r,
            doc.get_ref(*r).ok().and_then(|o| o.as_dict().cloned()).unwrap_or_default(),
        ),
        Some(Object::Dict(d)) => (Ref::new(writer.allocate(Object::Null).num, 0), d.clone()),
        _ => (Ref::new(writer.allocate(Object::Null).num, 0), Dict::new()),
    };
    Ok((catalog_ref, catalog, af_ref, af_dict))
}

/// Add a new interactive text field onto `page_index`.
pub fn create_text_field(
    doc: &Document,
    page_index: usize,
    name: &str,
    rect_display: [f64; 4],
    default_value: &str,
) -> Result<Vec<u8>> {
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

    let mut writer = crate::metadata::incremental_writer(doc);
    let (catalog_ref, mut catalog, af_ref, mut af_dict) = ensure_acroform(doc, &mut writer)?;

    let w = (rect[2] - rect[0]).abs().max(24.0);
    let h = (rect[3] - rect[1]).abs().max(16.0);
    let ap_stream = format!(
        "q 0.96 0.97 1 rg 0 0 {w:.2} {h:.2} re f 0.4 0.5 0.7 RG 0.8 w 0.5 0.5 {:.2} {:.2} re S \
         BT /Helv 10 Tf 0 g 4 {:.2} Td ({}) Tj ET Q\n",
        w - 1.0,
        h - 1.0,
        (h - 10.0) * 0.5 + 1.0,
        pdf_escape_ascii(default_value)
    );
    let mut ap_d = Dict::new();
    ap_d.insert("Type".into(), Object::name("XObject"));
    ap_d.insert("Subtype".into(), Object::name("Form"));
    ap_d.insert(
        "BBox".into(),
        Object::Array(vec![Object::Int(0), Object::Int(0), Object::Real(w), Object::Real(h)]),
    );
    let ap_ref = writer.allocate(Object::Stream(Stream::new(ap_d, ap_stream.into_bytes())));

    let mut field = Dict::new();
    field.insert("Type".into(), Object::name("Annot"));
    field.insert("Subtype".into(), Object::name("Widget"));
    field.insert("FT".into(), Object::name("Tx"));
    field.insert("T".into(), Object::Str(encode_text_string(name)));
    field.insert("V".into(), Object::Str(encode_text_string(default_value)));
    field.insert("DV".into(), Object::Str(encode_text_string(default_value)));
    field.insert(
        "Rect".into(),
        Object::Array(rect.iter().map(|v| Object::Real(*v)).collect()),
    );
    field.insert("DA".into(), Object::Str(b"/Helv 10 Tf 0 g".to_vec()));
    field.insert("F".into(), Object::Int(4));
    field.insert("P".into(), Object::Ref(page_ref));
    let mut ap = Dict::new();
    ap.insert("N".into(), Object::Ref(ap_ref));
    field.insert("AP".into(), Object::Dict(ap));
    let field_ref = writer.allocate(Object::Dict(field));

    let mut fields = af_dict
        .get("Fields")
        .map(|o| doc.resolve(o))
        .and_then(|o| o.as_array().map(|a| a.to_vec()))
        .unwrap_or_default();
    fields.push(Object::Ref(field_ref));
    af_dict.insert("Fields".into(), Object::Array(fields));
    af_dict.insert("NeedAppearances".into(), Object::Bool(true));
    writer.put(af_ref.num, Object::Dict(af_dict));
    catalog.insert("AcroForm".into(), Object::Ref(af_ref));
    writer.put(catalog_ref.num, Object::Dict(catalog));

    let mut page_dict = node.dict.clone();
    let mut annots = page_dict
        .get("Annots")
        .map(|o| doc.resolve(o))
        .and_then(|o| o.as_array().map(|a| a.to_vec()))
        .unwrap_or_default();
    annots.push(Object::Ref(field_ref));
    page_dict.insert("Annots".into(), Object::Array(annots));
    writer.put(page_ref.num, Object::Dict(page_dict));

    writer.finish()
}

/// Add a new interactive checkbox widget onto `page_index`.
pub fn create_checkbox(
    doc: &Document,
    page_index: usize,
    name: &str,
    rect_display: [f64; 4],
    checked: bool,
) -> Result<Vec<u8>> {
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

    let mut writer = crate::metadata::incremental_writer(doc);
    let (catalog_ref, mut catalog, af_ref, mut af_dict) = ensure_acroform(doc, &mut writer)?;
    let state = if checked { "Yes" } else { "Off" };

    let mut field = Dict::new();
    field.insert("Type".into(), Object::name("Annot"));
    field.insert("Subtype".into(), Object::name("Widget"));
    field.insert("FT".into(), Object::name("Btn"));
    field.insert("T".into(), Object::Str(encode_text_string(name)));
    field.insert("V".into(), Object::name(state));
    field.insert("AS".into(), Object::name(state));
    field.insert("Ff".into(), Object::Int(0));
    field.insert(
        "Rect".into(),
        Object::Array(rect.iter().map(|v| Object::Real(*v)).collect()),
    );
    field.insert("F".into(), Object::Int(4));
    field.insert("P".into(), Object::Ref(page_ref));
    let field_ref = writer.allocate(Object::Dict(field));

    let mut fields = af_dict
        .get("Fields")
        .map(|o| doc.resolve(o))
        .and_then(|o| o.as_array().map(|a| a.to_vec()))
        .unwrap_or_default();
    fields.push(Object::Ref(field_ref));
    af_dict.insert("Fields".into(), Object::Array(fields));
    writer.put(af_ref.num, Object::Dict(af_dict));
    catalog.insert("AcroForm".into(), Object::Ref(af_ref));
    writer.put(catalog_ref.num, Object::Dict(catalog));

    let mut page_dict = node.dict.clone();
    let mut annots = page_dict
        .get("Annots")
        .map(|o| doc.resolve(o))
        .and_then(|o| o.as_array().map(|a| a.to_vec()))
        .unwrap_or_default();
    annots.push(Object::Ref(field_ref));
    page_dict.insert("Annots".into(), Object::Array(annots));
    writer.put(page_ref.num, Object::Dict(page_dict));

    writer.finish()
}

/// Export all AcroForm field names and values as CSV.
pub fn export_form_csv(doc: &Document) -> Result<String> {
    let fields = read_fields(doc)?;
    let mut out = String::from("name,value,read_only,required\n");
    for f in fields {
        let name = f.name.replace('"', "\"\"");
        let val = f.value.replace('"', "\"\"");
        out.push_str(&format!("\"{name}\",\"{val}\",{},{}\n", f.read_only, f.required));
    }
    Ok(out)
}

/// Export all AcroForm field values as Adobe-compatible XFDF XML.
pub fn export_form_xfdf(doc: &Document) -> Result<String> {
    let fields = read_fields(doc)?;
    let mut out = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <xfdf xmlns=\"http://ns.adobe.com/xfdf/\">\n\
         <fields>\n",
    );
    for f in fields {
        out.push_str(&format!(
            "  <field name=\"{}\"><value>{}</value></field>\n",
            xml_escape(&f.name),
            xml_escape(&f.value)
        ));
    }
    out.push_str("</fields>\n</xfdf>\n");
    Ok(out)
}

/// Import `<field name="..."><value>...</value></field>` XFDF data into matching fields,
/// decoding XML entities in both names and values.
pub fn import_form_xfdf(doc: &Document, xfdf: &str) -> Result<(Vec<u8>, usize)> {
    let mut bytes = doc.raw_bytes().to_vec();
    let mut applied = 0usize;
    for el in crate::pro_features::parse_xml_elements(xfdf, &["field"]) {
        let Some(name) = el.attr("name") else { continue };
        let Some(val_el) = crate::pro_features::parse_xml_elements(&el.raw_inner, &["value"])
            .into_iter()
            .next()
        else {
            continue;
        };
        let value = crate::pro_features::xml_unescape(&val_el.raw_inner);
        if let Ok(next) = set_field(&Document::from_bytes(bytes.clone())?, name, &value) {
            bytes = next;
            applied += 1;
        }
    }
    Ok((bytes, applied))
}

/// Clear all writable form field values.
pub fn reset_form(doc: &Document) -> Result<Vec<u8>> {
    let fields = read_fields(doc)?;
    let mut bytes = doc.raw_bytes().to_vec();
    for f in fields {
        if !f.read_only {
            if let Ok(next) = set_field(&Document::from_bytes(bytes.clone())?, &f.name, "") {
                bytes = next;
            }
        }
    }
    Ok(bytes)
}

// ---------------------------------------------------------------------------
// Embedded Attachments
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AttachmentInfo {
    pub name: String,
    pub description: String,
    pub size: usize,
}

/// List embedded files attached under `/Catalog /Names /EmbeddedFiles`.
pub fn list_attachments(doc: &Document) -> Vec<AttachmentInfo> {
    let Some(cat_ref) = doc.catalog_ref() else { return Vec::new() };
    let Ok(cat) = doc.get_ref(cat_ref) else { return Vec::new() };
    let Some(cat) = cat.as_dict() else { return Vec::new() };
    let Some(names) = cat.get("Names").map(|o| doc.resolve(o)) else { return Vec::new() };
    let Some(names) = names.as_dict() else { return Vec::new() };
    let Some(ef) = names.get("EmbeddedFiles").map(|o| doc.resolve(o)) else { return Vec::new() };
    let Some(ef) = ef.as_dict() else { return Vec::new() };
    let Some(arr) = ef.get("Names").map(|o| doc.resolve(o)) else { return Vec::new() };
    let Some(arr) = arr.as_array() else { return Vec::new() };

    let mut out = Vec::new();
    for chunk in arr.chunks(2) {
        if chunk.len() < 2 {
            break;
        }
        let name = chunk[0]
            .as_str_bytes()
            .map(decode_text_string)
            .unwrap_or_default();
        let spec = doc.resolve(&chunk[1]);
        let desc = spec
            .as_dict()
            .and_then(|d| d.get("Desc"))
            .and_then(|o| o.as_str_bytes())
            .map(decode_text_string)
            .unwrap_or_default();
        let size = spec
            .as_dict()
            .and_then(|d| d.get("EF"))
            .map(|o| doc.resolve(o))
            .and_then(|o| o.as_dict().and_then(|ef_d| ef_d.get("F")).cloned())
            .map(|o| doc.resolve(&o))
            .and_then(|o| match o {
                Object::Stream(s) => s
                    .dict
                    .get("Params")
                    .and_then(|p| p.as_dict())
                    .and_then(|p| p.get("Size"))
                    .and_then(|x| x.as_i64())
                    .map(|v| v.max(0) as usize)
                    .or_else(|| Some(s.raw.len())),
                _ => None,
            })
            .unwrap_or(0);
        out.push(AttachmentInfo { name, description: desc, size });
    }
    out
}

/// Attach a file stream into `/Catalog /Names /EmbeddedFiles`.
pub fn add_attachment(
    doc: &Document,
    filename: &str,
    data: &[u8],
    description: &str,
) -> Result<Vec<u8>> {
    let cat_ref = doc
        .catalog_ref()
        .ok_or_else(|| Error::Unsupported("document has no catalog".into()))?;
    let mut cat = doc.get_ref(cat_ref)?.as_dict().cloned().unwrap_or_default();
    let mut writer = crate::metadata::incremental_writer(doc);

    let mut enc = ZlibEncoder::new(Vec::new(), Compression::default());
    enc.write_all(data)
        .map_err(|e| Error::Filter(format!("compress attachment failed: {e}")))?;
    let compressed = enc
        .finish()
        .map_err(|e| Error::Filter(format!("compress finish failed: {e}")))?;

    let mut params = Dict::new();
    params.insert("Size".into(), Object::Int(data.len() as i64));
    let mut stream_dict = Dict::new();
    stream_dict.insert("Type".into(), Object::name("EmbeddedFile"));
    stream_dict.insert("Filter".into(), Object::name("FlateDecode"));
    stream_dict.insert("Params".into(), Object::Dict(params));
    let ef_stream_ref = writer.allocate(Object::Stream(Stream::new(stream_dict, compressed)));

    let mut ef_map = Dict::new();
    ef_map.insert("F".into(), Object::Ref(ef_stream_ref));
    let mut filespec = Dict::new();
    filespec.insert("Type".into(), Object::name("Filespec"));
    filespec.insert("F".into(), Object::Str(encode_text_string(filename)));
    filespec.insert("UF".into(), Object::Str(encode_text_string(filename)));
    if !description.is_empty() {
        filespec.insert("Desc".into(), Object::Str(encode_text_string(description)));
    }
    filespec.insert("EF".into(), Object::Dict(ef_map));
    let spec_ref = writer.allocate(Object::Dict(filespec));

    let mut names_dict = cat
        .get("Names")
        .map(|o| doc.resolve(o))
        .and_then(|o| o.as_dict().cloned())
        .unwrap_or_default();
    let mut ef_dict = names_dict
        .get("EmbeddedFiles")
        .map(|o| doc.resolve(o))
        .and_then(|o| o.as_dict().cloned())
        .unwrap_or_default();
    let mut list = ef_dict
        .get("Names")
        .map(|o| doc.resolve(o))
        .and_then(|o| o.as_array().map(|a| a.to_vec()))
        .unwrap_or_default();
    list.push(Object::Str(encode_text_string(filename)));
    list.push(Object::Ref(spec_ref));
    ef_dict.insert("Names".into(), Object::Array(list));
    let ef_tree_ref = writer.allocate(Object::Dict(ef_dict));
    names_dict.insert("EmbeddedFiles".into(), Object::Ref(ef_tree_ref));
    let names_ref = writer.allocate(Object::Dict(names_dict));
    cat.insert("Names".into(), Object::Ref(names_ref));
    writer.put(cat_ref.num, Object::Dict(cat));
    writer.finish()
}

/// Extract an embedded file by name.
pub fn extract_attachment(doc: &Document, target_name: &str) -> Result<Vec<u8>> {
    let cat_ref = doc
        .catalog_ref()
        .ok_or_else(|| Error::Unsupported("document has no catalog".into()))?;
    let cat = doc.get_ref(cat_ref)?.as_dict().cloned().unwrap_or_default();
    let names = cat
        .get("Names")
        .map(|o| doc.resolve(o))
        .and_then(|o| o.as_dict().cloned())
        .ok_or_else(|| Error::Unsupported("no attachments found".into()))?;
    let ef = names
        .get("EmbeddedFiles")
        .map(|o| doc.resolve(o))
        .and_then(|o| o.as_dict().cloned())
        .ok_or_else(|| Error::Unsupported("no attachments found".into()))?;
    let arr = ef
        .get("Names")
        .map(|o| doc.resolve(o))
        .and_then(|o| o.as_array().map(|a| a.to_vec()))
        .unwrap_or_default();
    for chunk in arr.chunks(2) {
        if chunk.len() < 2 {
            break;
        }
        let name = chunk[0].as_str_bytes().map(decode_text_string).unwrap_or_default();
        if name == target_name {
            let spec = doc.resolve(&chunk[1]);
            let fobj = spec
                .as_dict()
                .and_then(|d| d.get("EF"))
                .map(|o| doc.resolve(o))
                .and_then(|o| o.as_dict().and_then(|d| d.get("F")).cloned())
                .map(|o| doc.resolve(&o));
            if let Some(Object::Stream(s)) = fobj {
                return decode_stream(&s);
            }
        }
    }
    Err(Error::Unsupported(format!("attachment '{target_name}' not found")))
}

// ---------------------------------------------------------------------------
// Document Inventory (Fonts, Images, Layers, Tags)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FontInfo {
    pub name: String,
    pub subtype: String,
    pub embedded: bool,
}

pub fn list_fonts(doc: &Document) -> Vec<FontInfo> {
    let Ok(pages) = collect_pages(doc) else { return Vec::new() };
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for page in &pages {
        let Some(res) = page.effective("Resources").map(|o| doc.resolve(o)) else { continue };
        let Some(fonts) = res.as_dict().and_then(|d| d.get("Font")).map(|o| doc.resolve(o)) else {
            continue;
        };
        let Some(fdict) = fonts.as_dict() else { continue };
        for (_key, val) in fdict {
            let obj = doc.resolve(val);
            let Some(d) = obj.as_dict() else { continue };
            let name = d
                .get("BaseFont")
                .and_then(|o| o.as_name())
                .unwrap_or("Unnamed")
                .to_string();
            let subtype = d
                .get("Subtype")
                .and_then(|o| o.as_name())
                .unwrap_or("Unknown")
                .to_string();
            let embedded = d
                .get("FontDescriptor")
                .map(|o| doc.resolve(o))
                .and_then(|o| {
                    o.as_dict().map(|fd| {
                        fd.contains_key("FontFile")
                            || fd.contains_key("FontFile2")
                            || fd.contains_key("FontFile3")
                    })
                })
                .unwrap_or(false);
            if seen.insert(name.clone()) {
                out.push(FontInfo { name, subtype, embedded });
            }
        }
    }
    out
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ImageAssetInfo {
    pub page: usize,
    pub name: String,
    pub width: i64,
    pub height: i64,
    pub color_space: String,
}

pub fn list_images(doc: &Document) -> Vec<ImageAssetInfo> {
    let Ok(pages) = collect_pages(doc) else { return Vec::new() };
    let mut out = Vec::new();
    for (idx, page) in pages.iter().enumerate() {
        let Some(res) = page.effective("Resources").map(|o| doc.resolve(o)) else { continue };
        let Some(xobj) = res.as_dict().and_then(|d| d.get("XObject")).map(|o| doc.resolve(o)) else {
            continue;
        };
        let Some(xdict) = xobj.as_dict() else { continue };
        for (name, val) in xdict {
            let obj = doc.resolve(val);
            let Object::Stream(s) = obj else { continue };
            if s.dict.get("Subtype").and_then(|o| o.as_name()) != Some("Image") {
                continue;
            }
            out.push(ImageAssetInfo {
                page: idx,
                name: name.clone(),
                width: s.dict.get("Width").and_then(|o| o.as_i64()).unwrap_or(0),
                height: s.dict.get("Height").and_then(|o| o.as_i64()).unwrap_or(0),
                color_space: s
                    .dict
                    .get("ColorSpace")
                    .and_then(|o| o.as_name())
                    .unwrap_or("Other")
                    .to_string(),
            });
        }
    }
    out
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LayerInfo {
    pub name: String,
}

pub fn list_layers(doc: &Document) -> Vec<LayerInfo> {
    let Some(cat_ref) = doc.catalog_ref() else { return Vec::new() };
    let Ok(cat) = doc.get_ref(cat_ref) else { return Vec::new() };
    let Some(ocp) = cat.as_dict().and_then(|d| d.get("OCProperties")).map(|o| doc.resolve(o)) else {
        return Vec::new();
    };
    let Some(ocgs) = ocp.as_dict().and_then(|d| d.get("OCGs")).map(|o| doc.resolve(o)) else {
        return Vec::new();
    };
    let Some(arr) = ocgs.as_array() else { return Vec::new() };
    arr.iter()
        .filter_map(|o| {
            let d = doc.resolve(o);
            let name = d
                .as_dict()
                .and_then(|d| d.get("Name"))
                .and_then(|x| x.as_str_bytes())
                .map(decode_text_string)?;
            Some(LayerInfo { name })
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Digital Signatures (`/ByteRange` + SHA-256 integrity seal)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SignatureStatus {
    /// Cryptographic signature verified against a configured trusted public key.
    Trusted,
    /// Cryptographic signature matches embedded `/AFPubKey`, but the key is not trusted (self-asserted signer).
    IntegrityOnlyUntrusted,
    /// Unkeyed SHA-256 `/ByteRange` checksum matches; does NOT authenticate signer identity.
    UnkeyedIntegritySeal,
    /// Signature field is present but unsigned.
    Unsigned,
    /// Signature or digest verification failed, malformed, or tampered.
    Invalid,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SignatureInfo {
    pub field_name: String,
    pub signer: String,
    pub reason: String,
    pub location: String,
    pub date: String,
    pub valid: bool,
    pub message: String,
    pub status: SignatureStatus,
    pub trusted: bool,
    pub covers_full_file: bool,
    pub key_fingerprint: Option<String>,
}

/// Digitally seal the document with a SHA-256 `/ByteRange` signature dictionary
/// and place a crisp visible signature stamp on `page_index`.
pub fn sign_document(
    doc: &Document,
    signer: &str,
    reason: &str,
    location: &str,
    page_index: usize,
    rect_display: [f64; 4],
) -> Result<Vec<u8>> {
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
    let w = (rect[2] - rect[0]).abs().max(150.0);
    let h = (rect[3] - rect[1]).abs().max(48.0);
    let date = now_pdf_date();
    let placeholder_hex = vec![0u8; 32]; // 32-byte SHA-256 digest placeholder (64 hex chars)

    let mut writer = crate::metadata::incremental_writer(doc);
    let (catalog_ref, mut catalog, af_ref, mut af_dict) = ensure_acroform(doc, &mut writer)?;

    let mut sig = Dict::new();
    sig.insert("Type".into(), Object::name("Sig"));
    // Uses private AcroForge Filter/SubFilter because /Contents holds a raw 32-byte
    // unkeyed SHA-256 checksum rather than DER PKCS#7 SignedData.
    sig.insert("Filter".into(), Object::name("AcroForge.SHA256"));
    sig.insert("SubFilter".into(), Object::name("acroforge.sha256.seal"));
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
    sig.insert("Contents".into(), Object::Str(placeholder_hex.clone()));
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
        "q\n0.95 0.97 1 rg 0 0 {w:.2} {h:.2} re f\n\
         0.09 0.34 0.96 RG 1.4 w 0.7 0.7 {:.2} {:.2} re S\n\
         0.09 0.34 0.96 rg BT /AFSig 8.5 Tf 1 0 0 1 8 {:.2} Tm (Digitally signed by {}) Tj ET\n\
         0.20 0.22 0.28 rg BT /AFSig 7.0 Tf 1 0 0 1 8 {:.2} Tm (Reason: {}) Tj ET\n\
         0.35 0.38 0.44 rg BT /AFSig 6.5 Tf 1 0 0 1 8 8 Tm ({}  |  AcroForge SHA-256) Tj ET\nQ\n",
        w - 1.4,
        h - 1.4,
        h - 15.0,
        pdf_escape_ascii(signer),
        h - 27.0,
        pdf_escape_ascii(reason),
        pdf_escape_ascii(&date)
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
    writer.put(catalog_ref.num, Object::Dict(catalog));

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

    // Patch ByteRange with fixed-width numbers and compute real SHA-256 over the excluded bytes.
    let contents_needle = format!("<{}>", "00".repeat(32));
    let br_needle = "[1000000000 1000000000 1000000000 1000000000]";
    let Some(c_pos) = find_bytes(&out, contents_needle.as_bytes()) else {
        return Ok(out);
    };
    let c_end = c_pos + contents_needle.len();
    let b0 = 0usize;
    let l0 = c_pos;
    let b1 = c_end;
    let l1 = out.len().saturating_sub(b1);
    let br_replacement = format!("[{b0:010} {l0:010} {b1:010} {l1:010}]");
    if let Some(br_pos) = find_bytes(&out, br_needle.as_bytes()) {
        if br_replacement.len() == br_needle.len() {
            out[br_pos..br_pos + br_needle.len()].copy_from_slice(br_replacement.as_bytes());
        }
    }
    let mut hasher = Sha256::new();
    hasher.update(&out[b0..b0 + l0]);
    hasher.update(&out[b1..b1 + l1]);
    let digest = hasher.finalize();
    let hex: String = digest.iter().map(|b| format!("{b:02X}")).collect();
    let patched_contents = format!("<{hex}>");
    out[c_pos..c_end].copy_from_slice(patched_contents.as_bytes());

    Ok(out)
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).rposition(|w| w == needle)
}

/// Inspect and verify every `/Sig` field (supports Ed25519 asymmetric & SHA-256 ByteRange seals).
pub fn verify_signatures(doc: &Document) -> Vec<SignatureInfo> {
    crate::pro_features::verify_signatures_full(doc)
}

// ---------------------------------------------------------------------------
// Accessibility Audit & Auto-Tagging + Preflight
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Severity {
    Pass,
    Warning,
    Error,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AuditFinding {
    pub category: String,
    pub rule: String,
    pub severity: Severity,
    pub detail: String,
}

/// Run a real PDF/UA-inspired accessibility audit.
pub fn accessibility_check(doc: &Document) -> Vec<AuditFinding> {
    let mut findings = Vec::new();
    let meta = metadata::read(doc);
    let pages = collect_pages(doc).unwrap_or_default();
    let cat = doc
        .catalog_ref()
        .and_then(|r| doc.get_ref(r).ok())
        .and_then(|o| o.as_dict().cloned())
        .unwrap_or_default();

    findings.push(AuditFinding {
        category: "Document".into(),
        rule: "Document Title".into(),
        severity: if meta.title.trim().is_empty() { Severity::Error } else { Severity::Pass },
        detail: if meta.title.trim().is_empty() {
            "Title is missing in document metadata.".into()
        } else {
            format!("Title set: {}", meta.title)
        },
    });

    let has_lang = cat.get("Lang").and_then(|o| o.as_str_bytes()).map(|b| !b.is_empty()).unwrap_or(false);
    findings.push(AuditFinding {
        category: "Document".into(),
        rule: "Primary Language (/Lang)".into(),
        severity: if has_lang { Severity::Pass } else { Severity::Error },
        detail: if has_lang {
            "Primary language is specified.".into()
        } else {
            "Missing /Lang entry in Catalog (use Auto-Tag to fix).".into()
        },
    });

    let marked = cat
        .get("MarkInfo")
        .map(|o| doc.resolve(o))
        .and_then(|o| o.as_dict().and_then(|d| d.get("Marked")).and_then(|b| b.as_bool()))
        .unwrap_or(false);
    let has_tree = cat.contains_key("StructTreeRoot");
    findings.push(AuditFinding {
        category: "Structure".into(),
        rule: "Tagged PDF".into(),
        severity: if marked && has_tree { Severity::Pass } else { Severity::Error },
        detail: if marked && has_tree {
            "Document is marked tagged with /StructTreeRoot.".into()
        } else {
            "Document is untagged (use Auto-Tag to add structural tags).".into()
        },
    });

    let page_refs: Vec<Ref> = pages.iter().filter_map(|p| p.r).collect();
    let bm_count = crate::bookmarks::read(doc, &page_refs).len();
    findings.push(AuditFinding {
        category: "Navigation".into(),
        rule: "Bookmarks".into(),
        severity: if pages.len() > 4 && bm_count == 0 { Severity::Warning } else { Severity::Pass },
        detail: format!("{} pages, {} top-level bookmark(s).", pages.len(), bm_count),
    });

    let fields = read_fields(doc).unwrap_or_default();
    let missing_tips = fields.iter().filter(|f| f.tooltip.trim().is_empty()).count();
    findings.push(AuditFinding {
        category: "Forms".into(),
        rule: "Field Tooltips".into(),
        severity: if missing_tips > 0 { Severity::Warning } else { Severity::Pass },
        detail: format!("{} field(s), {} missing tooltip (/TU).", fields.len(), missing_tips),
    });

    let perm_ok = doc
        .security()
        .map(|s| (s.permissions as u32 & acroforge_cos::permissions::EXTRACT_FOR_ACCESS) != 0)
        .unwrap_or(true);
    findings.push(AuditFinding {
        category: "Security".into(),
        rule: "Screen-Reader Text Access".into(),
        severity: if perm_ok { Severity::Pass } else { Severity::Error },
        detail: if perm_ok {
            "Content extraction for accessibility is permitted.".into()
        } else {
            "Security permissions block assistive technology.".into()
        },
    });

    findings
}

/// Auto-tag an untagged PDF by adding `/Lang`, `/MarkInfo`, `/ViewerPreferences`, and `/StructTreeRoot`.
pub fn auto_tag_document(doc: &Document, lang: &str, title: &str) -> Result<Vec<u8>> {
    let cat_ref = doc
        .catalog_ref()
        .ok_or_else(|| Error::Unsupported("document has no catalog".into()))?;
    let mut cat = doc.get_ref(cat_ref)?.as_dict().cloned().unwrap_or_default();
    let mut writer = crate::metadata::incremental_writer(doc);

    cat.insert("Lang".into(), Object::Str(encode_text_string(lang)));
    cat.insert("MarkInfo".into(), Object::dict([("Marked", Object::Bool(true))]));
    cat.insert(
        "ViewerPreferences".into(),
        Object::dict([("DisplayDocTitle", Object::Bool(true))]),
    );

    let pages = collect_pages(doc)?;
    let mut doc_elem = Dict::new();
    doc_elem.insert("Type".into(), Object::name("StructElem"));
    doc_elem.insert("S".into(), Object::name("Document"));
    let mut kids = Vec::new();
    let st_ref = Ref::new(writer.allocate(Object::Null).num, 0);
    let doc_elem_ref = Ref::new(writer.allocate(Object::Null).num, 0);

    for p in &pages {
        let mut pe = Dict::new();
        pe.insert("Type".into(), Object::name("StructElem"));
        pe.insert("S".into(), Object::name("Part"));
        pe.insert("P".into(), Object::Ref(doc_elem_ref));
        if let Some(pr) = p.r {
            pe.insert("Pg".into(), Object::Ref(pr));
        }
        kids.push(Object::Ref(writer.allocate(Object::Dict(pe))));
    }
    doc_elem.insert("P".into(), Object::Ref(st_ref));
    doc_elem.insert("K".into(), Object::Array(kids));
    writer.put(doc_elem_ref.num, Object::Dict(doc_elem));

    let mut struct_tree = Dict::new();
    struct_tree.insert("Type".into(), Object::name("StructTreeRoot"));
    struct_tree.insert("K".into(), Object::Ref(doc_elem_ref));
    writer.put(st_ref.num, Object::Dict(struct_tree));
    cat.insert("StructTreeRoot".into(), Object::Ref(st_ref));
    writer.put(cat_ref.num, Object::Dict(cat));

    let bytes = writer.finish()?;
    if !title.trim().is_empty() {
        let d2 = Document::from_bytes(bytes)?;
        let mut m = metadata::read(&d2);
        if m.title.trim().is_empty() {
            m.title = title.trim().to_string();
        }
        m.mod_date = now_pdf_date();
        return metadata::write(&d2, &m);
    }
    Ok(bytes)
}

/// Print-production preflight inspection.
pub fn preflight_check(doc: &Document) -> Vec<AuditFinding> {
    let mut findings = Vec::new();
    let info = metadata::info(doc);
    let pages = collect_pages(doc).unwrap_or_default();
    let fonts = list_fonts(doc);
    let images = list_images(doc);

    findings.push(AuditFinding {
        category: "Format".into(),
        rule: "PDF Version".into(),
        severity: Severity::Pass,
        detail: format!("PDF {} ({} bytes, {} pages).", info.version, info.size, info.pages),
    });

    let non_embedded = fonts.iter().filter(|f| !f.embedded).count();
    findings.push(AuditFinding {
        category: "Fonts".into(),
        rule: "Embedded Fonts".into(),
        severity: if non_embedded > 0 { Severity::Warning } else { Severity::Pass },
        detail: format!("{} font(s) total, {} not embedded.", fonts.len(), non_embedded),
    });

    let rgb_images = images.iter().filter(|i| i.color_space.contains("RGB")).count();
    findings.push(AuditFinding {
        category: "Color".into(),
        rule: "Image Color Spaces".into(),
        severity: if rgb_images > 0 { Severity::Warning } else { Severity::Pass },
        detail: format!("{} image(s) total, {} in RGB (convert for CMYK press).", images.len(), rgb_images),
    });

    let mut hairlines = 0usize;
    for p in &pages {
        let content = String::from_utf8_lossy(&page_content_bytes(doc, p)).into_owned();
        for tok in content.split_whitespace() {
            let _ = tok;
        }
        for w in content.lines() {
            if w.trim() == "0 w" || w.trim().starts_with("0.0 w") || w.trim().starts_with("0.1 w") {
                hairlines += 1;
            }
        }
    }
    findings.push(AuditFinding {
        category: "Geometry".into(),
        rule: "Hairline Strokes (<0.25pt)".into(),
        severity: if hairlines > 0 { Severity::Warning } else { Severity::Pass },
        detail: if hairlines > 0 {
            format!("{hairlines} hairline stroke command(s) detected (use Hairline Fix).")
        } else {
            "No hairline strokes detected.".into()
        },
    });

    let missing_trim = pages.iter().filter(|p| !p.dict.contains_key("TrimBox")).count();
    findings.push(AuditFinding {
        category: "Boxes".into(),
        rule: "TrimBox / BleedBox".into(),
        severity: if missing_trim > 0 { Severity::Warning } else { Severity::Pass },
        detail: format!("{} of {} page(s) missing explicit TrimBox.", missing_trim, pages.len()),
    });

    findings.push(AuditFinding {
        category: "Security".into(),
        rule: "Encryption".into(),
        severity: if info.encryption.is_some() { Severity::Warning } else { Severity::Pass },
        detail: info.encryption.unwrap_or_else(|| "Unencrypted (press-ready).".into()),
    });

    findings
}

/// Convert RGB/CMYK content-stream color operators (`rg`/`RG`/`k`/`K`) to `DeviceGray`
/// using a byte-preserving lexer that leaves strings, comments, and inline images intact.
pub fn convert_to_grayscale(doc: &Document) -> Result<Vec<u8>> {
    rewrite_page_content(doc, |raw| {
        let tokens = crate::pro_features::lex_content_stream(raw);
        let mut edits: Vec<(usize, usize, Vec<u8>)> = Vec::new();
        let mut ops: Vec<crate::pro_features::ContentToken> = Vec::new();
        let mut dict_depth = 0usize;
        let mut array_depth = 0usize;

        for tok in tokens {
            match tok.kind {
                crate::pro_features::ContentTokenKind::DictStart => dict_depth += 1,
                crate::pro_features::ContentTokenKind::DictEnd => dict_depth = dict_depth.saturating_sub(1),
                crate::pro_features::ContentTokenKind::ArrayStart if dict_depth == 0 => {
                    array_depth += 1;
                    ops.clear();
                }
                crate::pro_features::ContentTokenKind::ArrayEnd if dict_depth == 0 => {
                    array_depth = array_depth.saturating_sub(1);
                    ops.clear();
                }
                crate::pro_features::ContentTokenKind::InlineImage => ops.clear(),
                crate::pro_features::ContentTokenKind::Word if dict_depth == 0 && array_depth == 0 => {
                    let word = &raw[tok.start..tok.end];
                    if (word == b"rg" || word == b"RG") && ops.len() >= 3 {
                        let base = ops.len() - 3;
                        let p = |i: usize| std::str::from_utf8(&raw[ops[base + i].start..ops[base + i].end]).ok().and_then(|s| s.parse::<f64>().ok());
                        if let (Some(r), Some(g), Some(b)) = (p(0), p(1), p(2)) {
                            let gray = (0.299 * r + 0.587 * g + 0.114 * b).clamp(0.0, 1.0);
                            let op = if word == b"rg" { "g" } else { "G" };
                            edits.push((ops[base].start, tok.end, format!("{gray:.3} {op}").into_bytes()));
                        }
                        ops.clear();
                    } else if (word == b"k" || word == b"K") && ops.len() >= 4 {
                        let base = ops.len() - 4;
                        let p = |i: usize| std::str::from_utf8(&raw[ops[base + i].start..ops[base + i].end]).ok().and_then(|s| s.parse::<f64>().ok());
                        if let (Some(c), Some(m), Some(y), Some(k)) = (p(0), p(1), p(2), p(3)) {
                            let r = (1.0 - c) * (1.0 - k);
                            let g = (1.0 - m) * (1.0 - k);
                            let b = (1.0 - y) * (1.0 - k);
                            let gray = (0.299 * r + 0.587 * g + 0.114 * b).clamp(0.0, 1.0);
                            let op = if word == b"k" { "g" } else { "G" };
                            edits.push((ops[base].start, tok.end, format!("{gray:.3} {op}").into_bytes()));
                        }
                        ops.clear();
                    } else if std::str::from_utf8(word).ok().and_then(|s| s.parse::<f64>().ok()).is_some() {
                        ops.push(tok);
                    } else {
                        ops.clear();
                    }
                }
                _ => {
                    if dict_depth == 0 && array_depth == 0 {
                        ops.clear();
                    }
                }
            }
        }
        apply_byte_edits(raw, edits)
    })
}

/// Replace any line width operator `w` below `min_width_pts` with `min_width_pts`
/// using a byte-preserving lexer that leaves strings, comments, and inline images intact.
pub fn hairline_fix(doc: &Document, min_width_pts: f64) -> Result<Vec<u8>> {
    let min_w = min_width_pts.clamp(0.25, 4.0);
    rewrite_page_content(doc, |raw| {
        let tokens = crate::pro_features::lex_content_stream(raw);
        let mut edits: Vec<(usize, usize, Vec<u8>)> = Vec::new();
        let mut ops: Vec<crate::pro_features::ContentToken> = Vec::new();
        let mut dict_depth = 0usize;
        let mut array_depth = 0usize;

        for tok in tokens {
            match tok.kind {
                crate::pro_features::ContentTokenKind::DictStart => dict_depth += 1,
                crate::pro_features::ContentTokenKind::DictEnd => dict_depth = dict_depth.saturating_sub(1),
                crate::pro_features::ContentTokenKind::ArrayStart if dict_depth == 0 => {
                    array_depth += 1;
                    ops.clear();
                }
                crate::pro_features::ContentTokenKind::ArrayEnd if dict_depth == 0 => {
                    array_depth = array_depth.saturating_sub(1);
                    ops.clear();
                }
                crate::pro_features::ContentTokenKind::InlineImage => ops.clear(),
                crate::pro_features::ContentTokenKind::Word if dict_depth == 0 && array_depth == 0 => {
                    let word = &raw[tok.start..tok.end];
                    if word == b"w" && !ops.is_empty() {
                        let last = ops[ops.len() - 1];
                        if let Some(v) = std::str::from_utf8(&raw[last.start..last.end])
                            .ok()
                            .and_then(|s| s.parse::<f64>().ok())
                        {
                            if v < min_w {
                                edits.push((last.start, tok.end, format!("{min_w:.2} w").into_bytes()));
                            }
                        }
                        ops.clear();
                    } else if std::str::from_utf8(word).ok().and_then(|s| s.parse::<f64>().ok()).is_some() {
                        ops.push(tok);
                    } else {
                        ops.clear();
                    }
                }
                _ => {
                    if dict_depth == 0 && array_depth == 0 {
                        ops.clear();
                    }
                }
            }
        }
        apply_byte_edits(raw, edits)
    })
}

fn apply_byte_edits(raw: &[u8], mut edits: Vec<(usize, usize, Vec<u8>)>) -> Vec<u8> {
    if edits.is_empty() {
        return raw.to_vec();
    }
    edits.sort_by_key(|(s, e, _)| (*s, *e));
    let mut out = Vec::with_capacity(raw.len());
    let mut cursor = 0usize;
    for (s, e, repl) in edits {
        if s < cursor {
            continue;
        }
        out.extend_from_slice(&raw[cursor..s]);
        out.extend_from_slice(&repl);
        cursor = e;
    }
    out.extend_from_slice(&raw[cursor..]);
    out
}

fn rewrite_page_content(doc: &Document, transform: impl Fn(&[u8]) -> Vec<u8>) -> Result<Vec<u8>> {
    let pages = collect_pages(doc)?;
    let mut writer = crate::metadata::incremental_writer(doc);
    for page in &pages {
        let Some(page_ref) = page.r else { continue };
        let raw = page_content_bytes(doc, page);
        if raw.is_empty() {
            continue;
        }
        let updated = transform(&raw);
        let mut enc = ZlibEncoder::new(Vec::new(), Compression::default());
        let _ = enc.write_all(&updated);
        let stream = match enc.finish() {
            Ok(compressed) if compressed.len() < updated.len() => {
                let mut d = Dict::new();
                d.insert("Filter".into(), Object::name("FlateDecode"));
                Stream::new(d, compressed)
            }
            _ => Stream::new(Dict::new(), updated),
        };
        let content_ref = writer.allocate(Object::Stream(stream));
        let mut page_dict = page.dict.clone();
        page_dict.insert("Contents".into(), Object::Ref(content_ref));
        writer.put(page_ref.num, Object::Dict(page_dict));
    }
    writer.finish()
}

/// Convert a rendered `Pixmap` into a grayscale output preview.
pub fn output_preview_grayscale(pix: &tiny_skia::Pixmap) -> tiny_skia::Pixmap {
    let mut out = pix.clone();
    for px in out.pixels_mut() {
        let d = px.demultiply();
        let l = (0.299 * d.red() as f32 + 0.587 * d.green() as f32 + 0.114 * d.blue() as f32)
            .clamp(0.0, 255.0) as u8;
        if let Some(p) = tiny_skia::PremultipliedColorU8::from_rgba(l, l, l, d.alpha()) {
            *px = p;
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Compare Documents
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PageDiffSummary {
    pub page: usize,
    pub added_lines: Vec<String>,
    pub removed_lines: Vec<String>,
    pub pixel_diff_pct: f32,
}

pub struct CompareReport {
    pub pages_a: usize,
    pub pages_b: usize,
    pub diffs: Vec<PageDiffSummary>,
    pub diff_image: Option<tiny_skia::Pixmap>,
}

/// Compare two PDF documents semantically (line diff) and visually (pixel diff heatmap).
pub fn compare_documents(
    a: &Session,
    b: &Session,
    diff_page_index: usize,
) -> Result<CompareReport> {
    let max_p = a.page_count().max(b.page_count());
    let mut diffs = Vec::new();
    let mut diff_image = None;

    for idx in 0..max_p {
        let ta = a.page_text(idx).map(|i| items_to_text(&i)).unwrap_or_default();
        let tb = b.page_text(idx).map(|i| items_to_text(&i)).unwrap_or_default();
        let set_a: HashSet<&str> = ta.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
        let set_b: HashSet<&str> = tb.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
        let removed_lines: Vec<String> = set_a.difference(&set_b).map(|s| s.to_string()).collect();
        let added_lines: Vec<String> = set_b.difference(&set_a).map(|s| s.to_string()).collect();

        let mut pixel_diff_pct = 0.0f32;
        if idx < a.page_count() && idx < b.page_count() {
            let scale = if idx == diff_page_index { 1.0 } else { 0.35 };
            if let (Ok(pa), Ok(pb)) = (a.render(idx, scale, 1800), b.render(idx, scale, 1800)) {
                let w = pa.width().max(pb.width());
                let h = pa.height().max(pb.height());
                let mut canvas = if idx == diff_page_index {
                    tiny_skia::Pixmap::new(w, h)
                } else {
                    None
                };
                let mut changed = 0usize;
                let total = (w as usize) * (h as usize);
                for y in 0..h {
                    for x in 0..w {
                        let ca = pa.pixel(x, y);
                        let cb = pb.pixel(x, y);
                        let is_diff = match (ca, cb) {
                            (Some(p1), Some(p2)) => {
                                (p1.red() as i32 - p2.red() as i32).abs()
                                    + (p1.green() as i32 - p2.green() as i32).abs()
                                    + (p1.blue() as i32 - p2.blue() as i32).abs()
                                    > 24
                            }
                            _ => true,
                        };
                        if is_diff {
                            changed += 1;
                        }
                        if let Some(ref mut c) = canvas {
                            let color = if is_diff {
                                tiny_skia::PremultipliedColorU8::from_rgba(220, 48, 60, 255)
                            } else if let Some(p1) = ca {
                                // Dim unchanged pixels for crisp redline clarity.
                                let r = ((p1.red() as u16 + 255) / 2) as u8;
                                let g = ((p1.green() as u16 + 255) / 2) as u8;
                                let bl = ((p1.blue() as u16 + 255) / 2) as u8;
                                tiny_skia::PremultipliedColorU8::from_rgba(r, g, bl, 255)
                            } else {
                                tiny_skia::PremultipliedColorU8::from_rgba(255, 255, 255, 255)
                            };
                            if let Some(col) = color {
                                c.pixels_mut()[(y * w + x) as usize] = col;
                            }
                        }
                    }
                }
                if total > 0 {
                    pixel_diff_pct = (changed as f32 / total as f32) * 100.0;
                }
                if idx == diff_page_index {
                    diff_image = canvas;
                }
            }
        }
        diffs.push(PageDiffSummary {
            page: idx,
            added_lines,
            removed_lines,
            pixel_diff_pct,
        });
    }

    Ok(CompareReport {
        pages_a: a.page_count(),
        pages_b: b.page_count(),
        diffs,
        diff_image,
    })
}

// ---------------------------------------------------------------------------
// PDF Optimizer (GC + Flate compression)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct OptimizeReport {
    pub bytes: Vec<u8>,
    pub before_bytes: usize,
    pub after_bytes: usize,
    pub objects_kept: usize,
    pub streams_compressed: usize,
}

/// Garbage-collect unreachable PDF objects and Flate-compress uncompressed streams.
pub fn optimize_pdf(doc: &Document) -> Result<OptimizeReport> {
    let before_bytes = doc.raw_bytes().len();
    let Some(cat_ref) = doc.catalog_ref() else {
        return Err(Error::Unsupported("document has no catalog".into()));
    };

    let mut roots = vec![cat_ref];
    if let Some(Object::Ref(r)) = doc.trailer().get("Info") {
        roots.push(*r);
    }
    let live = reachable(doc, &roots);

    let mut builder = PdfBuilder::new();
    let mut map = std::collections::HashMap::new();
    let mut streams_compressed = 0usize;

    let root_obj = import_object(&mut builder, doc, &Object::Ref(cat_ref), &mut map)?;
    if let Object::Ref(r) = root_obj {
        builder.root = Some(r);
    }
    if let Some(Object::Ref(info_r)) = doc.trailer().get("Info") {
        if let Ok(Object::Ref(r)) = import_object(&mut builder, doc, &Object::Ref(*info_r), &mut map)
        {
            builder.info = Some(r);
        }
    }

    let keys: Vec<u32> = builder.objects.keys().copied().collect();
    for k in keys {
        if let Some(Object::Stream(s)) = builder.objects.get(&k).cloned() {
            if !s.dict.contains_key("Filter") && s.raw.len() > 64 {
                let mut enc = ZlibEncoder::new(Vec::new(), Compression::best());
                if enc.write_all(&s.raw).is_ok() {
                    if let Ok(comp) = enc.finish() {
                        if comp.len() + 20 < s.raw.len() {
                            streams_compressed += 1;
                            let mut d = s.dict.clone();
                            d.insert("Filter".into(), Object::name("FlateDecode"));
                            d.insert("Length".into(), Object::Int(comp.len() as i64));
                            builder.objects.insert(k, Object::Stream(Stream::new(d, comp)));
                        }
                    }
                }
            }
        }
    }

    // Preserve encryption for encrypted source documents on both output paths.
    let bytes = if builder.root.is_some() {
        if let Some(sec) = doc.security() {
            let id = doc.file_id().to_vec();
            builder.id0 = id.clone();
            builder.id1 = id;
            builder.finish_encrypted(sec)?
        } else {
            builder.finish()?
        }
    } else {
        let plan = acroforge_ops::Plan::all(&[doc])?;
        let out = acroforge_ops::assemble(&[doc], &plan)?;
        if doc.security().is_some() {
            let check = Document::from_bytes(out.clone());
            if !matches!(check, Err(Error::Password) | Err(Error::Encrypted))
                && check.ok().and_then(|d| d.security().map(|_| ())).is_none()
            {
                return Err(Error::Unsupported(
                    "refusing to emit plaintext output for an encrypted document".into(),
                ));
            }
        }
        out
    };
    let after_bytes = bytes.len();

    Ok(OptimizeReport {
        bytes,
        before_bytes,
        after_bytes,
        objects_kept: live.len(),
        streams_compressed,
    })
}

// ---------------------------------------------------------------------------
// Measurement Tools
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MeasureUnit {
    Pt,
    In,
    Mm,
    Cm,
    Ft,
    M,
}

impl MeasureUnit {
    pub fn label(self) -> &'static str {
        match self {
            MeasureUnit::Pt => "pt",
            MeasureUnit::In => "in",
            MeasureUnit::Mm => "mm",
            MeasureUnit::Cm => "cm",
            MeasureUnit::Ft => "ft",
            MeasureUnit::M => "m",
        }
    }

    pub fn from_pts(self, pts: f64) -> f64 {
        let inches = pts / 72.0;
        match self {
            MeasureUnit::Pt => pts,
            MeasureUnit::In => inches,
            MeasureUnit::Mm => inches * 25.4,
            MeasureUnit::Cm => inches * 2.54,
            MeasureUnit::Ft => inches / 12.0,
            MeasureUnit::M => inches * 0.0254,
        }
    }
}

pub fn measure_distance(p1: (f64, f64), p2: (f64, f64), unit: MeasureUnit, scale: f64) -> f64 {
    let pts = ((p2.0 - p1.0).powi(2) + (p2.1 - p1.1).powi(2)).sqrt() * scale.max(0.0001);
    unit.from_pts(pts)
}

pub fn measure_perimeter(points: &[(f64, f64)], closed: bool, unit: MeasureUnit, scale: f64) -> f64 {
    if points.len() < 2 {
        return 0.0;
    }
    let mut sum = 0.0;
    for w in points.windows(2) {
        sum += ((w[1].0 - w[0].0).powi(2) + (w[1].1 - w[0].1).powi(2)).sqrt();
    }
    if closed && points.len() > 2 {
        let a = points[points.len() - 1];
        let b = points[0];
        sum += ((b.0 - a.0).powi(2) + (b.1 - a.1).powi(2)).sqrt();
    }
    unit.from_pts(sum * scale.max(0.0001))
}

pub fn measure_area(points: &[(f64, f64)], unit: MeasureUnit, scale: f64) -> f64 {
    if points.len() < 3 {
        return 0.0;
    }
    let mut area2 = 0.0;
    for i in 0..points.len() {
        let (x1, y1) = points[i];
        let (x2, y2) = points[(i + 1) % points.len()];
        area2 += x1 * y2 - x2 * y1;
    }
    let sq_pts = (area2.abs() * 0.5) * scale.max(0.0001).powi(2);
    let factor = unit.from_pts(1.0);
    sq_pts * factor * factor
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redaction_stamp_signature_a11y_preflight_optimize_compare() {
        let base = crate::blank_document();
        let doc = Document::from_bytes(base.clone()).unwrap();

        // Stamp
        let stamped = add_stamp(&doc, 0, [72.0, 200.0, 220.0, 240.0], "Approved", (0.1, 0.6, 0.2), "Tervixa").unwrap();
        let d_stamp = Document::from_bytes(stamped.clone()).unwrap();
        assert!(!crate::annotate::list_annots(&d_stamp).unwrap().is_empty());

        // Redaction
        let marked = mark_redaction(&d_stamp, 0, [72.0, 120.0, 250.0, 160.0], "PII", "Tervixa").unwrap();
        let (redacted, n) = apply_redactions(&Document::from_bytes(marked).unwrap(), true).unwrap();
        assert_eq!(n, 1);
        assert!(metadata::read(&Document::from_bytes(redacted).unwrap()).title.is_empty());

        // Attachment
        let with_att = add_attachment(&doc, "hello.txt", b"Tervixa Forge data", "Note").unwrap();
        let d_att = Document::from_bytes(with_att).unwrap();
        assert_eq!(list_attachments(&d_att).len(), 1);
        assert_eq!(extract_attachment(&d_att, "hello.txt").unwrap(), b"Tervixa Forge data");

        // Unkeyed SHA-256 Seal + Tamper Verification
        let signed = sign_document(&doc, "Hritvik", "Approval", "India", 0, [72.0, 500.0, 280.0, 560.0]).unwrap();
        let sigs = verify_signatures(&Document::from_bytes(signed.clone()).unwrap());
        assert_eq!(sigs.len(), 1);
        assert!(!sigs[0].valid, "unkeyed SHA-256 seal must not report authenticated valid");
        assert_eq!(sigs[0].status, SignatureStatus::UnkeyedIntegritySeal);
        assert!(sigs[0].covers_full_file);

        // Tamper detection (mutate a byte inside the visible signature stream)
        let mut tampered = signed;
        let pos = tampered
            .windows(8)
            .position(|w| w == b"Approval")
            .expect("Expected ASCII Approval inside signature appearance stream");
        tampered[pos] = b'X';
        let sigs_bad = verify_signatures(&Document::from_bytes(tampered).unwrap());
        assert!(!sigs_bad[0].valid, "tamper not caught: {:?}", sigs_bad[0]);
        assert_eq!(sigs_bad[0].status, SignatureStatus::Invalid);

        // Accessibility + Auto-Tag
        let a11y_before = accessibility_check(&doc);
        assert!(a11y_before.iter().any(|f| f.severity == Severity::Error));
        let tagged = auto_tag_document(&doc, "en-US", "Tervixa Report").unwrap();
        let a11y_after = accessibility_check(&Document::from_bytes(tagged).unwrap());
        assert!(!a11y_after.iter().any(|f| f.severity == Severity::Error));

        // Preflight + Grayscale + Hairline + Optimize
        assert!(!preflight_check(&doc).is_empty());
        let gray = convert_to_grayscale(&doc).unwrap();
        let fixed = hairline_fix(&Document::from_bytes(gray).unwrap(), 0.5).unwrap();
        let opt = optimize_pdf(&Document::from_bytes(fixed).unwrap()).unwrap();
        assert!(opt.after_bytes > 100);

        // Compare
        let s1 = Session::from_bytes(base, None).unwrap();
        let s2 = Session::from_bytes(stamped, None).unwrap();
        let rep = compare_documents(&s1, &s2, 0).unwrap();
        assert_eq!(rep.pages_a, 1);
        assert!(rep.diff_image.is_some());

        // Measure
        assert!((measure_distance((0.0, 0.0), (72.0, 0.0), MeasureUnit::In, 1.0) - 1.0).abs() < 1e-6);
        assert!((measure_area(&[(0.0, 0.0), (72.0, 0.0), (72.0, 72.0), (0.0, 72.0)], MeasureUnit::In, 1.0) - 1.0).abs() < 1e-6);
    }

    #[test]
    fn form_creation_xfdf_csv_reset() {
        let doc = Document::from_bytes(crate::blank_document()).unwrap();
        let d1 = add_checkbox_and_text(&doc);
        let fields = read_fields(&d1).unwrap();
        assert_eq!(fields.len(), 2);
        assert!(export_form_csv(&d1).unwrap().contains("FullName"));
        let xfdf = export_form_xfdf(&d1).unwrap();
        assert!(xfdf.contains("Hritvik"));
        let reset = reset_form(&d1).unwrap();
        let r_fields = read_fields(&Document::from_bytes(reset).unwrap()).unwrap();
        assert_eq!(r_fields.iter().find(|f| f.name == "FullName").unwrap().value, "");
    }

    fn add_checkbox_and_text(doc: &Document) -> Document {
        let b1 = create_text_field(doc, 0, "FullName", [72.0, 300.0, 260.0, 324.0], "Hritvik").unwrap();
        let b2 = create_checkbox(&Document::from_bytes(b1).unwrap(), 0, "Agreed", [72.0, 340.0, 92.0, 360.0], true).unwrap();
        Document::from_bytes(b2).unwrap()
    }

    #[test]
    fn byte_preserving_grayscale_and_hairline_keep_comments_and_spaces() {
        let mut b = PdfBuilder::new();
        let pages_ref = b.add(Object::Null);
        let content = b.add_stream(
            Dict::new(),
            b"% keep comment\nBT (a  b) Tj ET\n1 0 0 rg 0.1 w\n".to_vec(),
        );
        let page = b.add(Object::dict([
            ("Type", Object::name("Page")),
            ("Parent", Object::Ref(pages_ref)),
            ("MediaBox", Object::Array(vec![Object::Int(0), Object::Int(0), Object::Int(200), Object::Int(200)])),
            ("Contents", Object::Ref(content)),
        ]));
        b.set(
            pages_ref,
            Object::dict([
                ("Type", Object::name("Pages")),
                ("Kids", Object::Array(vec![Object::Ref(page)])),
                ("Count", Object::Int(1)),
            ]),
        );
        let root = b.add(Object::dict([
            ("Type", Object::name("Catalog")),
            ("Pages", Object::Ref(pages_ref)),
        ]));
        b.root = Some(root);

        let d0 = Document::from_bytes(b.finish().unwrap()).unwrap();
        let gray = convert_to_grayscale(&d0).unwrap();
        let fixed = hairline_fix(&Document::from_bytes(gray).unwrap(), 0.5).unwrap();
        let df = Document::from_bytes(fixed).unwrap();
        let p = &collect_pages(&df).unwrap()[0];
        let out = String::from_utf8_lossy(&page_content_bytes(&df, p)).into_owned();
        assert!(out.contains("% keep comment\n"), "comment broken: {out}");
        assert!(out.contains("(a  b)"), "spaces collapsed: {out}");
        assert!(out.contains("0.299 g"), "gray missing: {out}");
        assert!(out.contains("0.50 w"), "hairline missing: {out}");
    }

    #[test]
    fn optimize_preserves_encryption_and_xfdf_decodes_entities() {
        let base = Document::from_bytes(crate::blank_document()).unwrap();
        let enc = crate::protect::protect(
            &base,
            "secret",
            "owner",
            crate::protect::Permissions::read_only(),
            crate::protect::Strength::Aes128,
        )
        .unwrap();
        let enc_doc = Document::from_bytes_with_password(enc, b"secret").unwrap();
        let opt = optimize_pdf(&enc_doc).unwrap();
        assert!(Document::from_bytes_with_password(opt.bytes.clone(), b"wrong").is_err());
        let reopened = Document::from_bytes_with_password(opt.bytes, b"secret").unwrap();
        assert!(reopened.security().is_some());

        let f_doc = create_text_field(&base, 0, "A&B", [72.0, 200.0, 220.0, 224.0], "old").unwrap();
        let xfdf = "<xfdf><fields><field name=\"A&amp;B\"><value>X&amp;Y &amp;lt;</value></field></fields></xfdf>";
        let (updated, n) = import_form_xfdf(&Document::from_bytes(f_doc).unwrap(), xfdf).unwrap();
        assert_eq!(n, 1);
        let fields = read_fields(&Document::from_bytes(updated).unwrap()).unwrap();
        assert_eq!(fields[0].name, "A&B");
        assert_eq!(fields[0].value, "X&Y &lt;");
    }

    #[test]
    fn direct_acroform_preserved_and_xmp_scrubbed_on_redaction() {
        let mut b = PdfBuilder::new();
        let pages_ref = b.add(Object::Null);
        let existing_field = b.add(Object::dict([
            ("Type", Object::name("Annot")),
            ("Subtype", Object::name("Widget")),
            ("FT", Object::name("Tx")),
            ("T", Object::Str(b"Existing".to_vec())),
            ("V", Object::Str(b"KeepMe".to_vec())),
            ("Rect", Object::Array(vec![Object::Int(10), Object::Int(10), Object::Int(80), Object::Int(30)])),
        ]));
        let xmp = b.add_stream(
            Object::dict([("Type", Object::name("Metadata")), ("Subtype", Object::name("XML"))])
                .as_dict()
                .unwrap()
                .clone(),
            b"<x:xmpmeta>TOP-SECRET-AUTHOR</x:xmpmeta>".to_vec(),
        );
        let content = b.add_stream(Dict::new(), b"BT /F1 12 Tf 72 700 Td (A) Tj ET".to_vec());
        let font = b.add(Object::dict([
            ("Type", Object::name("Font")),
            ("Subtype", Object::name("Type1")),
            ("BaseFont", Object::name("Helvetica")),
            ("Encoding", Object::name("WinAnsiEncoding")),
        ]));
        let page = b.add(Object::dict([
            ("Type", Object::name("Page")),
            ("Parent", Object::Ref(pages_ref)),
            ("MediaBox", Object::Array(vec![Object::Int(0), Object::Int(0), Object::Int(595), Object::Int(842)])),
            ("Resources", Object::dict([("Font", Object::dict([("F1", Object::Ref(font))]))])),
            ("Contents", Object::Ref(content)),
            ("Annots", Object::Array(vec![Object::Ref(existing_field)])),
        ]));
        b.set(
            pages_ref,
            Object::dict([
                ("Type", Object::name("Pages")),
                ("Kids", Object::Array(vec![Object::Ref(page)])),
                ("Count", Object::Int(1)),
            ]),
        );
        let root = b.add(Object::dict([
            ("Type", Object::name("Catalog")),
            ("Pages", Object::Ref(pages_ref)),
            ("Metadata", Object::Ref(xmp)),
            // Direct /AcroForm dictionary!
            ("AcroForm", Object::dict([("Fields", Object::Array(vec![Object::Ref(existing_field)]))])),
        ]));
        b.root = Some(root);

        let d0 = Document::from_bytes(b.finish().unwrap()).unwrap();
        let with_new = create_text_field(&d0, 0, "Added", [72.0, 200.0, 200.0, 224.0], "New").unwrap();
        assert_eq!(read_fields(&Document::from_bytes(with_new).unwrap()).unwrap().len(), 2);

        // Single-char search_and_redact purges previous revisions AND XMP metadata stream.
        let (redacted, count) = search_and_redact(&d0, "A", true, true, "QA").unwrap();
        assert_eq!(count, 1);
        assert!(
            !redacted.windows(17).any(|w| w == b"TOP-SECRET-AUTHOR"),
            "XMP metadata leaked after scrub"
        );
        assert!(
            !redacted.windows(3).any(|w| w == b"(A)"),
            "prior revision containing (A) survived non-incremental rewrite"
        );
    }

    #[test]
    fn redaction_rejects_overlapping_image_xobject() {
        let mut b = PdfBuilder::new();
        let pages_ref = b.add(Object::Null);
        let img = b.add_stream(
            Object::dict([
                ("Type", Object::name("XObject")),
                ("Subtype", Object::name("Image")),
                ("Width", Object::Int(1)),
                ("Height", Object::Int(1)),
                ("ColorSpace", Object::name("DeviceGray")),
                ("BitsPerComponent", Object::Int(8)),
            ])
            .as_dict()
            .unwrap()
            .clone(),
            vec![128],
        );
        let content = b.add_stream(Dict::new(), b"q 200 0 0 200 50 500 cm /Im0 Do Q".to_vec());
        let page = b.add(Object::dict([
            ("Type", Object::name("Page")),
            ("Parent", Object::Ref(pages_ref)),
            ("MediaBox", Object::Array(vec![Object::Int(0), Object::Int(0), Object::Int(595), Object::Int(842)])),
            ("Resources", Object::dict([("XObject", Object::dict([("Im0", Object::Ref(img))]))])),
            ("Contents", Object::Ref(content)),
        ]));
        b.set(
            pages_ref,
            Object::dict([
                ("Type", Object::name("Pages")),
                ("Kids", Object::Array(vec![Object::Ref(page)])),
                ("Count", Object::Int(1)),
            ]),
        );
        let root = b.add(Object::dict([
            ("Type", Object::name("Catalog")),
            ("Pages", Object::Ref(pages_ref)),
        ]));
        b.root = Some(root);

        let d0 = Document::from_bytes(b.finish().unwrap()).unwrap();
        let marked = mark_redaction(&d0, 0, [60.0, 200.0, 150.0, 300.0], "Img", "QA").unwrap();
        assert!(apply_redactions(&Document::from_bytes(marked).unwrap(), false).is_err());
    }

    #[test]
    fn search_and_redact_mid_line_preserves_adjacent_text() {
        let base = crate::create::create_from_text(
            "Quarterly Report SECRET Project Alpha\nPage text line for AcroForge QA.",
            "QA Report",
            crate::PageSize::A4,
            11.0,
        )
        .unwrap();
        let (redacted, count) =
            search_and_redact(&Document::from_bytes(base).unwrap(), "SECRET", true, false, "QA")
                .unwrap();
        assert_eq!(count, 1);
        let txt = Session::from_bytes(redacted, None).unwrap().all_text().unwrap();
        assert!(!txt.contains("SECRET"), "SECRET leaked: {txt}");
        assert!(txt.contains("Quarterly Report"), "prefix lost: {txt}");
        assert!(txt.contains("Project Alpha"), "suffix lost: {txt}");
    }
}
