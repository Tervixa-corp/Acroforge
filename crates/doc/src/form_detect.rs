//! Smart Form Field Auto-Detection ("Identify Forms").
//!
//! Scans page content streams for horizontal fill lines, thin underline rules,
//! underscore blanks (`_____`), empty rectangles, and checkbox squares; pairs
//! each candidate with its nearest adjacent text label; and emits interactive
//! AcroForm text and checkbox widgets in a single incremental revision.

use std::collections::HashSet;

use acroforge_cos::{
    encode_text_string, Dict, Document, Error, Object, Ref, Result, Stream,
};
use acroforge_ops::{collect_pages, display_to_user, page_content_bytes, PageNode};
use acroforge_render::TextItem;
use serde::{Deserialize, Serialize};

use crate::forms::read_fields;
use crate::metadata::incremental_writer;
use crate::pro_features::{lex_content_stream, user_point_to_display, ContentToken, ContentTokenKind};
use crate::session::Session;

/// Kind of form control inferred by [`detect_form_fields`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum DetectedFieldKind {
    Text,
    CheckBox,
}

/// One auto-detected form field candidate (coordinates in display space, Y down).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DetectedField {
    pub page: usize,
    pub name: String,
    pub label: String,
    pub kind: DetectedFieldKind,
    pub rect_display: [f64; 4],
}

/// Configuration for [`detect_form_fields`] and [`identify_and_create_forms`].
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FormDetectOptions {
    pub detect_lines: bool,
    pub detect_boxes: bool,
    pub detect_checkboxes: bool,
    pub skip_existing_overlap: bool,
    /// Zero-based page indices (`empty` = all pages).
    pub pages: Vec<usize>,
}

impl Default for FormDetectOptions {
    fn default() -> Self {
        Self {
            detect_lines: true,
            detect_boxes: true,
            detect_checkboxes: true,
            skip_existing_overlap: true,
            pages: Vec::new(),
        }
    }
}

/// Report returned by [`identify_and_create_forms`].
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FormDetectReport {
    pub pages_scanned: usize,
    pub text_fields_added: usize,
    pub checkboxes_added: usize,
    pub skipped_overlaps: usize,
    pub fields: Vec<DetectedField>,
}

/// Detect fillable text fields and checkboxes without modifying the PDF.
pub fn detect_form_fields(doc: &Document, opts: &FormDetectOptions) -> Result<Vec<DetectedField>> {
    let (fields, _skipped, _scanned) = scan_candidates(doc, opts)?;
    Ok(fields)
}

/// Detect fillable form fields across target pages and add them as interactive
/// AcroForm widgets in a single incremental revision.
pub fn identify_and_create_forms(
    doc: &Document,
    opts: &FormDetectOptions,
) -> Result<(Vec<u8>, FormDetectReport)> {
    let (fields, skipped_overlaps, pages_scanned) = scan_candidates(doc, opts)?;
    if fields.is_empty() {
        return Ok((
            doc.raw_bytes().to_vec(),
            FormDetectReport {
                pages_scanned,
                text_fields_added: 0,
                checkboxes_added: 0,
                skipped_overlaps,
                fields,
            },
        ));
    }

    let nodes = collect_pages(doc)?;
    let cat_ref = doc
        .catalog_ref()
        .ok_or_else(|| Error::Unsupported("document has no catalog".into()))?;
    let mut catalog = doc
        .get_ref(cat_ref)?
        .as_dict()
        .cloned()
        .unwrap_or_default();

    let mut writer = incremental_writer(doc);
    let (af_ref, mut af_dict) = match catalog.get("AcroForm") {
        Some(Object::Ref(r)) => (
            *r,
            doc.get_ref(*r)
                .ok()
                .and_then(|o| o.as_dict().cloned())
                .unwrap_or_default(),
        ),
        Some(Object::Dict(d)) => (Ref::new(writer.allocate(Object::Null).num, 0), d.clone()),
        _ => (Ref::new(writer.allocate(Object::Null).num, 0), Dict::new()),
    };

    let mut af_fields = af_dict
        .get("Fields")
        .map(|o| doc.resolve(o))
        .and_then(|o| o.as_array().map(|a| a.to_vec()))
        .unwrap_or_default();

    let mut page_annots_map: Vec<(usize, Vec<Object>)> = Vec::new();
    let get_page_annots = |map: &mut Vec<(usize, Vec<Object>)>, page_idx: usize, node: &PageNode| -> usize {
        if let Some(pos) = map.iter().position(|(i, _)| *i == page_idx) {
            return pos;
        }
        let annots = node
            .dict
            .get("Annots")
            .map(|o| doc.resolve(o))
            .and_then(|o| o.as_array().map(|a| a.to_vec()))
            .unwrap_or_default();
        map.push((page_idx, annots));
        map.len() - 1
    };

    let mut text_fields_added = 0usize;
    let mut checkboxes_added = 0usize;

    for f in &fields {
        let Some(node) = nodes.get(f.page) else { continue };
        let Some(page_ref) = node.r else { continue };
        let r_disp = f.rect_display;
        let (ux0, uy0) = display_to_user(node, r_disp[0], r_disp[3]);
        let (ux1, uy1) = display_to_user(node, r_disp[2], r_disp[1]);
        let rect = [ux0.min(ux1), uy0.min(uy1), ux0.max(ux1), uy0.max(uy1)];
        let w = (rect[2] - rect[0]).abs().max(10.0);
        let h = (rect[3] - rect[1]).abs().max(10.0);

        let mut field = Dict::new();
        field.insert("Type".into(), Object::name("Annot"));
        field.insert("Subtype".into(), Object::name("Widget"));
        field.insert("T".into(), Object::Str(encode_text_string(&f.name)));
        if !f.label.is_empty() {
            field.insert("TU".into(), Object::Str(encode_text_string(&f.label)));
        }
        field.insert(
            "Rect".into(),
            Object::Array(rect.iter().map(|v| Object::Real(*v)).collect()),
        );
        field.insert("F".into(), Object::Int(4));
        field.insert("P".into(), Object::Ref(page_ref));

        match f.kind {
            DetectedFieldKind::Text => {
                let ap_stream = format!(
                    "q 0.96 0.98 1 rg 0 0 {w:.2} {h:.2} re f 0.36 0.48 0.72 RG 0.7 w 0.35 0.35 {:.2} {:.2} re S Q\n",
                    (w - 0.7).max(1.0),
                    (h - 0.7).max(1.0),
                );
                let mut ap_d = Dict::new();
                ap_d.insert("Type".into(), Object::name("XObject"));
                ap_d.insert("Subtype".into(), Object::name("Form"));
                ap_d.insert(
                    "BBox".into(),
                    Object::Array(vec![Object::Int(0), Object::Int(0), Object::Real(w), Object::Real(h)]),
                );
                let ap_ref = writer.allocate(Object::Stream(Stream::new(ap_d, ap_stream.into_bytes())));
                let mut ap = Dict::new();
                ap.insert("N".into(), Object::Ref(ap_ref));
                field.insert("AP".into(), Object::Dict(ap));
                field.insert("FT".into(), Object::name("Tx"));
                field.insert("V".into(), Object::Str(Vec::new()));
                field.insert("DA".into(), Object::Str(b"/Helv 10 Tf 0 g".to_vec()));
                text_fields_added += 1;
            }
            DetectedFieldKind::CheckBox => {
                let off_stream = format!(
                    "q 1 1 1 rg 0 0 {w:.2} {h:.2} re f 0.25 0.32 0.45 RG 0.8 w 0.4 0.4 {:.2} {:.2} re S Q\n",
                    (w - 0.8).max(1.0),
                    (h - 0.8).max(1.0),
                );
                let yes_stream = format!(
                    "q 1 1 1 rg 0 0 {w:.2} {h:.2} re f 0.09 0.34 0.96 RG 0.9 w 0.4 0.4 {:.2} {:.2} re S 1.4 w {:.2} {:.2} m {:.2} {:.2} l {:.2} {:.2} l S Q\n",
                    (w - 0.8).max(1.0),
                    (h - 0.8).max(1.0),
                    w * 0.22,
                    h * 0.50,
                    w * 0.42,
                    h * 0.25,
                    w * 0.78,
                    h * 0.78,
                );
                let mk_ap = |body: String| {
                    let mut d = Dict::new();
                    d.insert("Type".into(), Object::name("XObject"));
                    d.insert("Subtype".into(), Object::name("Form"));
                    d.insert(
                        "BBox".into(),
                        Object::Array(vec![Object::Int(0), Object::Int(0), Object::Real(w), Object::Real(h)]),
                    );
                    Stream::new(d, body.into_bytes())
                };
                let off_ref = writer.allocate(Object::Stream(mk_ap(off_stream)));
                let yes_ref = writer.allocate(Object::Stream(mk_ap(yes_stream)));
                let mut states = Dict::new();
                states.insert("Off".into(), Object::Ref(off_ref));
                states.insert("Yes".into(), Object::Ref(yes_ref));
                let mut ap = Dict::new();
                ap.insert("N".into(), Object::Dict(states));
                field.insert("AP".into(), Object::Dict(ap));
                field.insert("FT".into(), Object::name("Btn"));
                field.insert("V".into(), Object::name("Off"));
                field.insert("AS".into(), Object::name("Off"));
                field.insert("Ff".into(), Object::Int(0));
                checkboxes_added += 1;
            }
        }

        let field_ref = writer.allocate(Object::Dict(field));
        af_fields.push(Object::Ref(field_ref));
        let pos = get_page_annots(&mut page_annots_map, f.page, node);
        page_annots_map[pos].1.push(Object::Ref(field_ref));
    }

    af_dict.insert("Fields".into(), Object::Array(af_fields));
    af_dict.insert("NeedAppearances".into(), Object::Bool(true));
    writer.put(af_ref.num, Object::Dict(af_dict));
    catalog.insert("AcroForm".into(), Object::Ref(af_ref));
    writer.put(cat_ref.num, Object::Dict(catalog));

    for (page_idx, annots) in page_annots_map {
        let Some(node) = nodes.get(page_idx) else { continue };
        let Some(page_ref) = node.r else { continue };
        let mut pdict = node.dict.clone();
        pdict.insert("Annots".into(), Object::Array(annots));
        writer.put_ref(page_ref, Object::Dict(pdict));
    }

    let bytes = writer.finish()?;
    Ok((
        bytes,
        FormDetectReport {
            pages_scanned,
            text_fields_added,
            checkboxes_added,
            skipped_overlaps,
            fields,
        },
    ))
}

// ---------------------------------------------------------------------------
// Candidate extraction & label pairing
// ---------------------------------------------------------------------------

struct RawCandidate {
    kind: DetectedFieldKind,
    rect_display: [f64; 4],
}

struct TextLine {
    text: String,
    bbox: [f64; 4],
}

fn scan_candidates(
    doc: &Document,
    opts: &FormDetectOptions,
) -> Result<(Vec<DetectedField>, usize, usize)> {
    let nodes = collect_pages(doc)?;
    let session = Session::from_bytes(doc.raw_bytes().to_vec(), None)?;
    let existing = read_fields(doc).unwrap_or_default();

    let mut used_names: HashSet<String> = existing.iter().map(|f| f.name.clone()).collect();
    let mut existing_display_by_page: Vec<Vec<[f64; 4]>> = vec![Vec::new(); nodes.len()];
    for f in &existing {
        for w in &f.widgets {
            if let Some(p) = w.page {
                if let Some(node) = nodes.get(p) {
                    let dr = user_rect_to_display(node, w.rect);
                    existing_display_by_page[p].push(dr);
                }
            }
        }
    }

    let target_pages: Vec<usize> = if opts.pages.is_empty() {
        (0..nodes.len()).collect()
    } else {
        opts.pages.iter().copied().filter(|&i| i < nodes.len()).collect()
    };

    let mut detected = Vec::new();
    let mut skipped_overlaps = 0usize;
    let mut field_seq = 1usize;
    let mut check_seq = 1usize;

    for &page_idx in &target_pages {
        let node = &nodes[page_idx];
        let (pw, ph) = node.size();
        let raw = page_content_bytes(doc, node);
        let text_items = session.page_text(page_idx).unwrap_or_default();
        let lines = group_text_lines(&text_items);

        let mut cands = extract_vector_candidates(&raw, node, pw, ph, opts);
        if opts.detect_lines {
            cands.extend(extract_underscore_candidates(&text_items, pw, ph));
        }

        // Remove duplicates and drop boxes filled with existing body text.
        let mut unique: Vec<RawCandidate> = Vec::new();
        for c in cands {
            if c.kind == DetectedFieldKind::Text && box_contains_text(&lines, c.rect_display) {
                continue;
            }
            if unique
                .iter()
                .any(|u| u.kind == c.kind && rects_iou(u.rect_display, c.rect_display) > 0.45)
            {
                continue;
            }
            if opts.skip_existing_overlap
                && existing_display_by_page[page_idx]
                    .iter()
                    .any(|&er| rects_iou(er, c.rect_display) > 0.25)
            {
                skipped_overlaps += 1;
                continue;
            }
            unique.push(c);
        }

        // Sort top-to-bottom, left-to-right for natural tab order.
        unique.sort_by(|a, b| {
            let dy = (a.rect_display[1] - b.rect_display[1]).abs();
            if dy > 8.0 {
                a.rect_display[1]
                    .partial_cmp(&b.rect_display[1])
                    .unwrap_or(std::cmp::Ordering::Equal)
            } else {
                a.rect_display[0]
                    .partial_cmp(&b.rect_display[0])
                    .unwrap_or(std::cmp::Ordering::Equal)
            }
        });

        for c in unique {
            let label = find_adjacent_label(&lines, c.rect_display, c.kind);
            let name = make_unique_name(&label, c.kind, &mut used_names, &mut field_seq, &mut check_seq);
            detected.push(DetectedField {
                page: page_idx,
                name,
                label,
                kind: c.kind,
                rect_display: c.rect_display,
            });
        }
    }

    Ok((detected, skipped_overlaps, target_pages.len()))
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

fn transform_pt(m: [f64; 6], x: f64, y: f64) -> (f64, f64) {
    (m[0] * x + m[2] * y + m[4], m[1] * x + m[3] * y + m[5])
}

fn user_rect_to_display(node: &PageNode, r: [f64; 4]) -> [f64; 4] {
    let corners = [
        user_point_to_display(node, r[0], r[1], true),
        user_point_to_display(node, r[2], r[1], true),
        user_point_to_display(node, r[2], r[3], true),
        user_point_to_display(node, r[0], r[3], true),
    ];
    let mut x0 = f64::INFINITY;
    let mut y0 = f64::INFINITY;
    let mut x1 = f64::NEG_INFINITY;
    let mut y1 = f64::NEG_INFINITY;
    for (x, y) in corners {
        x0 = x0.min(x);
        y0 = y0.min(y);
        x1 = x1.max(x);
        y1 = y1.max(y);
    }
    [x0, y0, x1, y1]
}

fn parse_num(raw: &[u8], tok: ContentToken) -> Option<f64> {
    if tok.kind != ContentTokenKind::Word {
        return None;
    }
    std::str::from_utf8(&raw[tok.start..tok.end])
        .ok()
        .and_then(|s| s.parse::<f64>().ok())
        .filter(|v| v.is_finite())
}

fn extract_vector_candidates(
    raw: &[u8],
    node: &PageNode,
    page_w: f64,
    page_h: f64,
    opts: &FormDetectOptions,
) -> Vec<RawCandidate> {
    let tokens = lex_content_stream(raw);
    let mut ctm = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
    let mut stack: Vec<[f64; 6]> = Vec::new();
    let mut nums: Vec<f64> = Vec::new();
    let mut dict_depth = 0usize;

    // Pending path segments & rectangles collected since last paint/n operator.
    let mut cur_pt: Option<(f64, f64)> = None;
    let mut start_pt: Option<(f64, f64)> = None;
    let mut segs: Vec<((f64, f64), (f64, f64))> = Vec::new();
    let mut rects: Vec<[f64; 4]> = Vec::new();
    let mut out = Vec::new();

    let flush_rect = |r: [f64; 4], out: &mut Vec<RawCandidate>| {
        let dr = user_rect_to_display(node, r);
        let w = (dr[2] - dr[0]).abs();
        let h = (dr[3] - dr[1]).abs();
        if dr[0] < -4.0 || dr[1] < -4.0 || dr[2] > page_w + 4.0 || dr[3] > page_h + 4.0 {
            return;
        }
        // Thin filled horizontal rule acts as a fill-in line.
        if opts.detect_lines && w >= 36.0 && w < page_w * 0.90 && h <= 2.4 {
            let y_line = (dr[1] + dr[3]) * 0.5;
            out.push(RawCandidate {
                kind: DetectedFieldKind::Text,
                rect_display: [dr[0], (y_line - 17.0).max(0.0), dr[2], (y_line + 1.0).min(page_h)],
            });
            return;
        }
        let ratio = w / h.max(0.1);
        if opts.detect_checkboxes && (7.5..=24.0).contains(&w) && (7.5..=24.0).contains(&h) && (0.68..=1.45).contains(&ratio) {
            out.push(RawCandidate {
                kind: DetectedFieldKind::CheckBox,
                rect_display: dr,
            });
        } else if opts.detect_boxes && w >= 36.0 && w < page_w * 0.90 && (11.0..=44.0).contains(&h) {
            out.push(RawCandidate {
                kind: DetectedFieldKind::Text,
                rect_display: dr,
            });
        }
    };

    for tok in tokens {
        match tok.kind {
            ContentTokenKind::DictStart => dict_depth += 1,
            ContentTokenKind::DictEnd => dict_depth = dict_depth.saturating_sub(1),
            ContentTokenKind::InlineImage => nums.clear(),
            ContentTokenKind::Word if dict_depth == 0 => {
                if let Some(v) = parse_num(raw, tok) {
                    nums.push(v);
                    continue;
                }
                let word = &raw[tok.start..tok.end];
                match word {
                    b"q" => stack.push(ctm),
                    b"Q" => {
                        if let Some(prev) = stack.pop() {
                            ctm = prev;
                        }
                    }
                    b"cm" if nums.len() >= 6 => {
                        let b = nums.len() - 6;
                        let m = [nums[b], nums[b + 1], nums[b + 2], nums[b + 3], nums[b + 4], nums[b + 5]];
                        ctm = mat_mul(m, ctm);
                    }
                    b"m" if nums.len() >= 2 => {
                        let b = nums.len() - 2;
                        let pt = transform_pt(ctm, nums[b], nums[b + 1]);
                        cur_pt = Some(pt);
                        start_pt = Some(pt);
                    }
                    b"l" if nums.len() >= 2 => {
                        let b = nums.len() - 2;
                        let pt = transform_pt(ctm, nums[b], nums[b + 1]);
                        if let Some(prev) = cur_pt {
                            segs.push((prev, pt));
                        }
                        cur_pt = Some(pt);
                    }
                    b"h" => {
                        if let (Some(c), Some(s)) = (cur_pt, start_pt) {
                            segs.push((c, s));
                            cur_pt = Some(s);
                        }
                    }
                    b"re" if nums.len() >= 4 => {
                        let b = nums.len() - 4;
                        let (x, y, rw, rh) = (nums[b], nums[b + 1], nums[b + 2], nums[b + 3]);
                        let p0 = transform_pt(ctm, x, y);
                        let p1 = transform_pt(ctm, x + rw, y + rh);
                        rects.push([p0.0.min(p1.0), p0.1.min(p1.1), p0.0.max(p1.0), p0.1.max(p1.1)]);
                    }
                    b"S" | b"s" | b"B" | b"b" | b"B*" | b"b*" => {
                        if matches!(word, b"s" | b"b" | b"b*") {
                            if let (Some(c), Some(s)) = (cur_pt, start_pt) {
                                segs.push((c, s));
                            }
                        }
                        for r in rects.drain(..) {
                            flush_rect(r, &mut out);
                        }
                        // Also detect 4-segment stroked rectangles.
                        if segs.len() == 4 {
                            if let Some(bb) = closed_axis_rect(&segs) {
                                flush_rect(bb, &mut out);
                                segs.clear();
                                cur_pt = None;
                                start_pt = None;
                                nums.clear();
                                continue;
                            }
                        }
                        if opts.detect_lines {
                            for (a, b_pt) in segs.drain(..) {
                                let da = user_point_to_display(node, a.0, a.1, true);
                                let db = user_point_to_display(node, b_pt.0, b_pt.1, true);
                                let dx = (db.0 - da.0).abs();
                                let dy = (db.1 - da.1).abs();
                                if dy <= 1.5 && dx >= 36.0 && dx < page_w * 0.90 {
                                    let x0 = da.0.min(db.0);
                                    let x1 = da.0.max(db.0);
                                    let y_line = (da.1 + db.1) * 0.5;
                                    out.push(RawCandidate {
                                        kind: DetectedFieldKind::Text,
                                        rect_display: [x0, (y_line - 17.0).max(0.0), x1, (y_line + 1.0).min(page_h)],
                                    });
                                }
                            }
                        } else {
                            segs.clear();
                        }
                        cur_pt = None;
                        start_pt = None;
                    }
                    b"f" | b"F" | b"f*" => {
                        // Only thin filled horizontal rules count as fill lines.
                        if opts.detect_lines {
                            for r in rects.drain(..) {
                                let dr = user_rect_to_display(node, r);
                                let w = (dr[2] - dr[0]).abs();
                                let h = (dr[3] - dr[1]).abs();
                                if w >= 36.0 && w < page_w * 0.90 && h <= 2.4 {
                                    let y_line = (dr[1] + dr[3]) * 0.5;
                                    out.push(RawCandidate {
                                        kind: DetectedFieldKind::Text,
                                        rect_display: [dr[0], (y_line - 17.0).max(0.0), dr[2], (y_line + 1.0).min(page_h)],
                                    });
                                }
                            }
                        } else {
                            rects.clear();
                        }
                        segs.clear();
                        cur_pt = None;
                        start_pt = None;
                    }
                    b"n" => {
                        rects.clear();
                        segs.clear();
                        cur_pt = None;
                        start_pt = None;
                    }
                    _ => {}
                }
                nums.clear();
            }
            _ => {
                if dict_depth == 0 {
                    nums.clear();
                }
            }
        }
    }
    out
}

fn closed_axis_rect(segs: &[((f64, f64), (f64, f64))]) -> Option<[f64; 4]> {
    let mut xs = Vec::with_capacity(8);
    let mut ys = Vec::with_capacity(8);
    let mut horiz = 0usize;
    let mut vert = 0usize;
    for &(a, b) in segs {
        let dx = (b.0 - a.0).abs();
        let dy = (b.1 - a.1).abs();
        if dy <= 1.2 && dx > 3.0 {
            horiz += 1;
        } else if dx <= 1.2 && dy > 3.0 {
            vert += 1;
        } else {
            return None;
        }
        xs.push(a.0);
        xs.push(b.0);
        ys.push(a.1);
        ys.push(b.1);
    }
    if horiz != 2 || vert != 2 {
        return None;
    }
    let x0 = xs.iter().copied().fold(f64::INFINITY, f64::min);
    let x1 = xs.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    let y0 = ys.iter().copied().fold(f64::INFINITY, f64::min);
    let y1 = ys.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    Some([x0, y0, x1, y1])
}

fn extract_underscore_candidates(items: &[TextItem], page_w: f64, page_h: f64) -> Vec<RawCandidate> {
    let mut out = Vec::new();
    let mut run_start: Option<&TextItem> = None;
    let mut run_end_x = 0.0f64;
    let mut run_y = 0.0f64;
    let mut run_len = 0usize;

    let flush = |start: Option<&TextItem>, end_x: f64, y: f64, len: usize, out: &mut Vec<RawCandidate>| {
        if let Some(st) = start {
            let width = end_x - st.x;
            if len >= 4 && width >= 24.0 && width < page_w * 0.90 {
                let top = (y - st.size.max(10.0) * 1.15).max(0.0);
                let bot = (y + 2.0).min(page_h);
                out.push(RawCandidate {
                    kind: DetectedFieldKind::Text,
                    rect_display: [st.x, top, end_x, bot],
                });
            }
        }
    };

    for it in items {
        let is_under = it.text.chars().all(|c| c == '_') && !it.text.is_empty();
        if is_under {
            if let Some(st) = run_start {
                if (it.y - run_y).abs() <= 3.0 && it.x - run_end_x <= st.size.max(8.0) * 0.4 {
                    run_end_x = run_end_x.max(it.end_x);
                    run_len += it.text.len();
                    continue;
                }
                flush(run_start, run_end_x, run_y, run_len, &mut out);
            }
            run_start = Some(it);
            run_end_x = it.end_x;
            run_y = it.y;
            run_len = it.text.len();
        } else {
            flush(run_start, run_end_x, run_y, run_len, &mut out);
            run_start = None;
            run_len = 0;
        }
    }
    flush(run_start, run_end_x, run_y, run_len, &mut out);
    out
}

fn group_text_lines(items: &[TextItem]) -> Vec<TextLine> {
    if items.is_empty() {
        return Vec::new();
    }
    let mut order: Vec<&TextItem> = items
        .iter()
        .filter(|it| !it.text.is_empty() && !it.text.chars().all(|c| c == '_'))
        .collect();
    order.sort_by(|a, b| {
        a.y.partial_cmp(&b.y)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(a.x.partial_cmp(&b.x).unwrap_or(std::cmp::Ordering::Equal))
    });

    // Split into label phrases on wide gaps so "Name: ____   Date: ____" keeps separate labels.
    let mut lines: Vec<TextLine> = Vec::new();
    let mut prev: Option<&TextItem> = None;
    for it in order {
        let bb = it.bbox();
        let append = if let Some(p) = prev {
            let sz = p.size.max(it.size).max(1.0);
            (it.y - p.y).abs() <= sz * 0.55 && (it.x - p.end_x) <= sz * 1.15
        } else {
            false
        };
        if append {
            if let Some(last) = lines.last_mut() {
                if let Some(p) = prev {
                    let sz = p.size.max(it.size).max(1.0);
                    if it.x - p.end_x > sz * 0.18 && !last.text.ends_with(' ') {
                        last.text.push(' ');
                    }
                }
                last.text.push_str(&it.text);
                last.bbox[0] = last.bbox[0].min(bb[0]);
                last.bbox[1] = last.bbox[1].min(bb[1]);
                last.bbox[2] = last.bbox[2].max(bb[2]);
                last.bbox[3] = last.bbox[3].max(bb[3]);
            }
        } else {
            lines.push(TextLine {
                text: it.text.clone(),
                bbox: bb,
            });
        }
        prev = Some(it);
    }
    lines
}

fn box_contains_text(lines: &[TextLine], rect: [f64; 4]) -> bool {
    let mut chars = 0usize;
    for line in lines {
        let cx = (line.bbox[0] + line.bbox[2]) * 0.5;
        let cy = (line.bbox[1] + line.bbox[3]) * 0.5;
        if cx > rect[0] + 2.0 && cx < rect[2] - 2.0 && cy > rect[1] + 2.0 && cy < rect[3] - 2.0 {
            chars += line.text.trim().chars().count();
        }
    }
    chars >= 2
}

fn find_adjacent_label(lines: &[TextLine], rect: [f64; 4], kind: DetectedFieldKind) -> String {
    let r_cy = (rect[1] + rect[3]) * 0.5;
    let mut best: Option<(f64, &str)> = None;

    // 1) Directly to the left on the same baseline band.
    for line in lines {
        let l_cy = (line.bbox[1] + line.bbox[3]) * 0.5;
        let gap = rect[0] - line.bbox[2];
        if (l_cy - r_cy).abs() <= 13.0 && gap >= -4.0 && gap <= 140.0 {
            let score = gap.max(0.0);
            if best.map(|(s, _)| score < s).unwrap_or(true) {
                best = Some((score, line.text.trim()));
            }
        }
    }
    // 2) For checkboxes, also check directly to the right.
    if best.is_none() && kind == DetectedFieldKind::CheckBox {
        for line in lines {
            let l_cy = (line.bbox[1] + line.bbox[3]) * 0.5;
            let gap = line.bbox[0] - rect[2];
            if (l_cy - r_cy).abs() <= 12.0 && gap >= -2.0 && gap <= 160.0 {
                let score = gap.max(0.0);
                if best.map(|(s, _)| score < s).unwrap_or(true) {
                    best = Some((score, line.text.trim()));
                }
            }
        }
    }
    // 3) Fallback: directly above the field with horizontal overlap.
    if best.is_none() {
        for line in lines {
            let gap = rect[1] - line.bbox[3];
            let horiz_overlap = line.bbox[2] > rect[0] - 8.0 && line.bbox[0] < rect[2] + 8.0;
            if horiz_overlap && gap >= -2.0 && gap <= 20.0 {
                let score = gap.max(0.0);
                if best.map(|(s, _)| score < s).unwrap_or(true) {
                    best = Some((score, line.text.trim()));
                }
            }
        }
    }

    best.map(|(_, s)| {
        s.trim_end_matches(|c: char| c == ':' || c == '_' || c.is_whitespace())
            .trim()
            .to_string()
    })
    .unwrap_or_default()
}

fn make_unique_name(
    label: &str,
    kind: DetectedFieldKind,
    used: &mut HashSet<String>,
    field_seq: &mut usize,
    check_seq: &mut usize,
) -> String {
    let base: String = label
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect::<String>()
        .split('_')
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("_");
    let stem = if !base.is_empty() {
        let mut s = base;
        if s.len() > 36 {
            s.truncate(36);
        }
        s
    } else {
        match kind {
            DetectedFieldKind::Text => {
                let n = *field_seq;
                *field_seq += 1;
                format!("Field_{n}")
            }
            DetectedFieldKind::CheckBox => {
                let n = *check_seq;
                *check_seq += 1;
                format!("Check_{n}")
            }
        }
    };
    if used.insert(stem.clone()) {
        return stem;
    }
    let mut n = 2usize;
    loop {
        let candidate = format!("{stem}_{n}");
        if used.insert(candidate.clone()) {
            return candidate;
        }
        n += 1;
    }
}

fn rects_iou(a: [f64; 4], b: [f64; 4]) -> f64 {
    let ix0 = a[0].max(b[0]);
    let iy0 = a[1].max(b[1]);
    let ix1 = a[2].min(b[2]);
    let iy1 = a[3].min(b[3]);
    if ix1 <= ix0 || iy1 <= iy0 {
        return 0.0;
    }
    let inter = (ix1 - ix0) * (iy1 - iy0);
    let area_a = (a[2] - a[0]).max(0.0) * (a[3] - a[1]).max(0.0);
    let area_b = (b[2] - b[0]).max(0.0) * (b[3] - b[1]).max(0.0);
    let union = (area_a + area_b - inter).max(1e-6);
    inter / union
}

#[cfg(test)]
mod tests {
    use super::*;
    use acroforge_cos::PdfBuilder;

    fn form_like_pdf_bytes() -> Vec<u8> {
        let mut b = PdfBuilder::new();
        let font = b.add(Object::dict([
            ("Type", Object::name("Font")),
            ("Subtype", Object::name("Type1")),
            ("BaseFont", Object::name("Helvetica")),
            ("Encoding", Object::name("WinAnsiEncoding")),
        ]));
        let mut fonts = Dict::new();
        fonts.insert("F1".into(), Object::Ref(font));
        let mut res = Dict::new();
        res.insert("Font".into(), Object::Dict(fonts));

        let stream = concat!(
            // Label + horizontal fill line
            "BT /F1 11 Tf 1 0 0 1 60 720 Tm (Full Name:) Tj ET\n",
            "0.5 w 140 718 m 360 718 l S\n",
            // Label + empty text rectangle
            "BT /F1 11 Tf 1 0 0 1 60 676 Tm (Email:) Tj ET\n",
            "140 668 220 20 re S\n",
            // Checkbox square + right label
            "60 632 12 12 re S\n",
            "BT /F1 11 Tf 1 0 0 1 80 634 Tm (Accept Terms) Tj ET\n",
            // Underscore blank
            "BT /F1 11 Tf 1 0 0 1 60 590 Tm (Signature: ____________) Tj ET\n",
            // Filled box containing body text (should NOT become a field!)
            "60 510 220 30 re S\n",
            "BT /F1 10 Tf 1 0 0 1 70 522 Tm (Already Filled Box Text) Tj ET\n",
        );
        let content = b.add_stream(Dict::new(), stream.as_bytes().to_vec());
        let pages_ref = b.add(Object::Null);
        let page = b.add(Object::dict([
            ("Type", Object::name("Page")),
            ("Parent", Object::Ref(pages_ref)),
            ("MediaBox", Object::Array(vec![Object::Int(0), Object::Int(0), Object::Int(612), Object::Int(792)])),
            ("Resources", Object::Dict(res)),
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
        b.finish().unwrap()
    }

    #[test]
    fn detects_lines_boxes_checkboxes_and_creates_acroform_fields() {
        let doc = Document::from_bytes(form_like_pdf_bytes()).unwrap();
        let detected = detect_form_fields(&doc, &FormDetectOptions::default()).unwrap();
        assert!(
            detected.iter().any(|f| f.kind == DetectedFieldKind::Text && f.label.contains("Full Name")),
            "missing Full Name line field: {detected:?}"
        );
        assert!(
            detected.iter().any(|f| f.kind == DetectedFieldKind::Text && f.label.contains("Email")),
            "missing Email box field: {detected:?}"
        );
        assert!(
            detected.iter().any(|f| f.kind == DetectedFieldKind::CheckBox && f.label.contains("Accept")),
            "missing Accept Terms checkbox: {detected:?}"
        );
        assert!(
            !detected.iter().any(|f| f.label.contains("Already Filled")),
            "occupied text box should not become a field: {detected:?}"
        );

        let (updated, report) = identify_and_create_forms(&doc, &FormDetectOptions::default()).unwrap();
        assert!(report.text_fields_added >= 2);
        assert_eq!(report.checkboxes_added, 1);

        let reopened = Document::from_bytes(updated).unwrap();
        let fields = read_fields(&reopened).unwrap();
        assert_eq!(fields.len(), report.text_fields_added + report.checkboxes_added);

        // Second pass skips existing overlapping fields.
        let (_u2, rep2) = identify_and_create_forms(&reopened, &FormDetectOptions::default()).unwrap();
        assert_eq!(rep2.text_fields_added + rep2.checkboxes_added, 0);
        assert!(rep2.skipped_overlaps >= 3);
    }
}
