//! Page enhancement and print-production operations built on `acroforge-cos`.
//!
//! Includes page boxes, reverse/duplicate/insert-blank pages, watermarks,
//! headers & footers, Bates numbering, printer marks, backgrounds, and text
//! overlays. All content edits merge resources cleanly and preserve existing
//! page content inside `q ... Q` graphics-state guards.

use std::collections::{BTreeMap, HashMap};

use acroforge_cos::{
    decode_stream, encode_text_string, import_object, Dict, Document, Error, IncrementalWriter,
    Object, PdfBuilder, Ref, Result, Stream,
};

use crate::assemble::{assemble, Plan, PlacedPage};
use crate::pages::{clip_crop_to_media, collect_pages, PageNode, Rect};

/// Standard PDF page boundary boxes (ISO 32000-1, 14.11.2).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PageBox {
    MediaBox,
    CropBox,
    BleedBox,
    TrimBox,
    ArtBox,
}

impl PageBox {
    pub fn key(self) -> &'static str {
        match self {
            PageBox::MediaBox => "MediaBox",
            PageBox::CropBox => "CropBox",
            PageBox::BleedBox => "BleedBox",
            PageBox::TrimBox => "TrimBox",
            PageBox::ArtBox => "ArtBox",
        }
    }
}

/// Find the highest object number in a document so new allocations never collide.
pub fn next_obj_num(doc: &Document) -> u32 {
    doc.xref_entries()
        .map(|(num, _)| *num)
        .max()
        .unwrap_or(0)
        .saturating_add(1)
        .max(1)
}

/// Create an [`IncrementalWriter`] preserving encryption when `doc` is protected.
pub(crate) fn incremental_writer_for(doc: &Document) -> IncrementalWriter<'_> {
    let mut w = IncrementalWriter::new(doc.raw_bytes(), doc.trailer(), next_obj_num(doc));
    if let Some(sec) = doc.security() {
        w.set_security(sec.clone());
    }
    w
}

/// Set any page boundary box (`MediaBox`, `CropBox`, `BleedBox`, `TrimBox`, `ArtBox`).
pub fn set_page_box(
    doc: &Document,
    pages: &[usize],
    box_kind: PageBox,
    rect: Rect,
) -> Result<Vec<u8>> {
    let nodes = collect_pages(doc)?;
    let mut w = incremental_writer_for(doc);
    let mut touched = 0usize;
    let normalized = [
        rect[0].min(rect[2]),
        rect[1].min(rect[3]),
        rect[0].max(rect[2]),
        rect[1].max(rect[3]),
    ];
    let obj_arr = Object::Array(normalized.iter().map(|v| Object::Real(*v)).collect());
    for &idx in pages {
        let Some(node) = nodes.get(idx) else { continue };
        let Some(r) = node.r else { continue };
        let mut dict = node.dict.clone();
        dict.insert(box_kind.key().to_string(), obj_arr.clone());
        w.put(r.num, Object::Dict(dict));
        touched += 1;
    }
    if touched == 0 {
        return Err(Error::Unsupported("no matching pages to update box".into()));
    }
    w.finish()
}

/// Reverse the order of every page in the document.
pub fn reverse_pages(doc: &Document) -> Result<Vec<u8>> {
    let n = collect_pages(doc)?.len();
    if n == 0 {
        return Err(Error::Unsupported("document has no pages".into()));
    }
    let mut plan = Plan::new();
    for i in (0..n).rev() {
        plan.push(PlacedPage::page(0, i));
    }
    assemble(&[doc], &plan)
}

/// Duplicate a page immediately after itself.
pub fn duplicate_page(doc: &Document, page: usize) -> Result<Vec<u8>> {
    let n = collect_pages(doc)?.len();
    if page >= n {
        return Err(Error::Unsupported(format!("page {page} is out of range")));
    }
    let mut plan = Plan::new();
    for i in 0..n {
        plan.push(PlacedPage::page(0, i));
        if i == page {
            plan.push(PlacedPage::page(0, i));
        }
    }
    assemble(&[doc], &plan)
}

/// Insert a blank page of `(width_pts, height_pts)` at index `at`.
pub fn insert_blank_page(
    doc: &Document,
    at: usize,
    width_pts: f64,
    height_pts: f64,
) -> Result<Vec<u8>> {
    let mut b = acroforge_cos::PdfBuilder::new();
    let pages_ref = b.add(Object::Null);
    let content = b.add_stream(Dict::new(), Vec::new());
    let page = b.add(Object::dict([
        ("Type", Object::name("Page")),
        ("Parent", Object::Ref(pages_ref)),
        (
            "MediaBox",
            Object::Array(vec![
                Object::Int(0),
                Object::Int(0),
                Object::Real(width_pts.max(72.0)),
                Object::Real(height_pts.max(72.0)),
            ]),
        ),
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
    let blank = Document::from_bytes(b.finish()?)?;
    crate::insert_pages(doc, at, &blank, &[0])
}

/// Escape text for a PDF literal string `(...)`.
pub fn pdf_escape_ascii(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 8);
    for ch in text.chars() {
        let b = if ch.is_ascii() { ch as u8 } else { b'?' };
        match b {
            b'(' => out.push_str("\\("),
            b')' => out.push_str("\\)"),
            b'\\' => out.push_str("\\\\"),
            b'\r' | b'\n' => out.push(' '),
            0x20..=0x7E => out.push(b as char),
            _ => out.push('?'),
        }
    }
    out
}

/// Convert display-space coordinates `(x, y)` (top-left origin, Y down) to PDF user space.
///
/// Accounts for page rotation and `/UserUnit` scaling so this is the exact
/// inverse of `render::PageInfo::base_matrix(1.0)`.
pub fn display_to_user(node: &PageNode, dx: f64, dy: f64) -> (f64, f64) {
    let [x0, y0, x1, y1] = node.crop_box();
    let u = node.user_unit();
    let dx = dx / u;
    let dy = dy / u;
    match node.rotate() {
        90 => (x0 + dy, y0 + dx),
        180 => (x1 - dx, y0 + dy),
        270 => (x1 - dy, y1 - dx),
        _ => (x0 + dx, y1 - dy),
    }
}

/// Basis vectors `(a, b, c, d)` for a PDF text matrix `a b c d tx ty Tm` so
/// baselines run left-to-right and ascenders point up in display space.
fn display_text_axes(node: &PageNode) -> (f64, f64, f64, f64) {
    match node.rotate() {
        90 => (0.0, 1.0, -1.0, 0.0),
        180 => (-1.0, 0.0, 0.0, -1.0),
        270 => (0.0, -1.0, 1.0, 0.0),
        _ => (1.0, 0.0, 0.0, 1.0),
    }
}

/// Append a page's existing `/Contents` streams to `parts`, flattening indirect arrays.
fn push_existing_contents(doc: &Document, node: &PageNode, parts: &mut Vec<Object>) {
    let Some(contents) = node.dict.get("Contents") else {
        return;
    };
    match contents {
        Object::Array(arr) => parts.extend(arr.iter().cloned()),
        Object::Ref(r) => match doc.resolve(contents) {
            Object::Array(arr) => parts.extend(arr),
            Object::Stream(_) => parts.push(Object::Ref(*r)),
            _ => {}
        },
        _ => {}
    }
}

fn unique_resource_name(existing: &Dict, preferred: &str) -> String {
    if !existing.contains_key(preferred) {
        return preferred.to_string();
    }
    let mut n = 1usize;
    loop {
        let candidate = format!("{preferred}_{n}");
        if !existing.contains_key(&candidate) {
            return candidate;
        }
        n += 1;
    }
}

fn today_iso_date() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let days = secs.div_euclid(86_400);
    // Howard Hinnant's civil_from_days (exact Gregorian UTC calendar).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    format!("{year:04}-{m:02}-{d:02}")
}

/// Read the raw decoded bytes of a page's `/Contents` streams.
pub fn page_content_bytes(doc: &Document, node: &PageNode) -> Vec<u8> {
    let Some(contents) = node.dict.get("Contents") else {
        return Vec::new();
    };
    let resolved = doc.resolve(contents);
    match resolved {
        Object::Stream(s) => decode_stream(&s).unwrap_or_default(),
        Object::Array(items) => {
            let mut out = Vec::new();
            for item in items {
                if let Object::Stream(s) = doc.resolve(&item) {
                    if let Ok(bytes) = decode_stream(&s) {
                        out.extend_from_slice(&bytes);
                        out.push(b'\n');
                    }
                }
            }
            out
        }
        _ => Vec::new(),
    }
}

/// Append (or prepend) a content stream to selected pages, optionally merging
/// extra Font and ExtGState resource entries.
pub fn apply_content_overlay(
    doc: &Document,
    target_pages: &[usize],
    make_stream: impl Fn(usize, &PageNode, usize) -> Vec<u8>,
    prepend: bool,
    extra_fonts: &BTreeMap<String, Object>,
    extra_extgstates: &BTreeMap<String, Object>,
) -> Result<Vec<u8>> {
    let nodes = collect_pages(doc)?;
    let total = nodes.len();
    let mut writer = incremental_writer_for(doc);
    let mut touched = 0usize;

    // Allocate shared extra fonts and ExtGStates once for all affected pages.
    let mut font_refs: Vec<(String, Ref)> = Vec::new();
    for (name, obj) in extra_fonts {
        font_refs.push((name.clone(), writer.allocate(obj.clone())));
    }
    let mut gs_refs: Vec<(String, Ref)> = Vec::new();
    for (name, obj) in extra_extgstates {
        gs_refs.push((name.clone(), writer.allocate(obj.clone())));
    }

    for &idx in target_pages {
        let Some(node) = nodes.get(idx) else { continue };
        let Some(page_ref) = node.r else { continue };
        let overlay = make_stream(idx, node, total);
        if overlay.is_empty() {
            continue;
        }
        let overlay_ref = writer.allocate(Object::Stream(Stream::new(Dict::new(), overlay)));

        // Wrap existing content in `q ... Q` so graphics state never leaks.
        let save_ref = writer.allocate(Object::Stream(Stream::new(Dict::new(), b"q\n".to_vec())));
        let restore_ref =
            writer.allocate(Object::Stream(Stream::new(Dict::new(), b"\nQ\n".to_vec())));

        let mut parts: Vec<Object> = Vec::new();
        if prepend {
            parts.push(Object::Ref(overlay_ref));
        }
        parts.push(Object::Ref(save_ref));
        push_existing_contents(doc, node, &mut parts);
        parts.push(Object::Ref(restore_ref));
        if !prepend {
            parts.push(Object::Ref(overlay_ref));
        }

        let mut page_dict = node.dict.clone();
        page_dict.insert("Contents".into(), Object::Array(parts));

        if !font_refs.is_empty() || !gs_refs.is_empty() {
            let mut resources = node
                .effective("Resources")
                .map(|o| doc.resolve(o))
                .and_then(|o| o.as_dict().cloned())
                .unwrap_or_default();
            if !font_refs.is_empty() {
                let mut fonts = resources
                    .get("Font")
                    .map(|o| doc.resolve(o))
                    .and_then(|o| o.as_dict().cloned())
                    .unwrap_or_default();
                for (name, r) in &font_refs {
                    fonts.insert(name.clone(), Object::Ref(*r));
                }
                resources.insert("Font".into(), Object::Dict(fonts));
            }
            if !gs_refs.is_empty() {
                let mut gstates = resources
                    .get("ExtGState")
                    .map(|o| doc.resolve(o))
                    .and_then(|o| o.as_dict().cloned())
                    .unwrap_or_default();
                for (name, r) in &gs_refs {
                    gstates.insert(name.clone(), Object::Ref(*r));
                }
                resources.insert("ExtGState".into(), Object::Dict(gstates));
            }
            let res_ref = writer.allocate(Object::Dict(resources));
            page_dict.insert("Resources".into(), Object::Ref(res_ref));
        }

        writer.put(page_ref.num, Object::Dict(page_dict));
        touched += 1;
    }

    if touched == 0 {
        return Err(Error::Unsupported("no pages were updated".into()));
    }
    writer.finish()
}

/// Like [`apply_content_overlay`], but allocates collision-free `Font` and
/// `ExtGState` names per page so existing resource bindings are never replaced.
pub fn apply_content_overlay_with_names(
    doc: &Document,
    target_pages: &[usize],
    make_stream: impl Fn(
        usize,
        &PageNode,
        usize,
        &BTreeMap<String, String>,
        &BTreeMap<String, String>,
    ) -> Vec<u8>,
    prepend: bool,
    extra_fonts: &BTreeMap<String, Object>,
    extra_extgstates: &BTreeMap<String, Object>,
) -> Result<Vec<u8>> {
    let nodes = collect_pages(doc)?;
    let total = nodes.len();
    let mut writer = incremental_writer_for(doc);
    let mut touched = 0usize;

    let mut font_refs: Vec<(String, Ref)> = Vec::new();
    for (name, obj) in extra_fonts {
        font_refs.push((name.clone(), writer.allocate(obj.clone())));
    }
    let mut gs_refs: Vec<(String, Ref)> = Vec::new();
    for (name, obj) in extra_extgstates {
        gs_refs.push((name.clone(), writer.allocate(obj.clone())));
    }

    for &idx in target_pages {
        let Some(node) = nodes.get(idx) else { continue };
        let Some(page_ref) = node.r else { continue };

        let mut resources = node
            .effective("Resources")
            .map(|o| doc.resolve(o))
            .and_then(|o| o.as_dict().cloned())
            .unwrap_or_default();
        let mut fonts = resources
            .get("Font")
            .map(|o| doc.resolve(o))
            .and_then(|o| o.as_dict().cloned())
            .unwrap_or_default();
        let mut gstates = resources
            .get("ExtGState")
            .map(|o| doc.resolve(o))
            .and_then(|o| o.as_dict().cloned())
            .unwrap_or_default();

        let mut assigned_fonts = BTreeMap::new();
        for (preferred, r) in &font_refs {
            let actual = unique_resource_name(&fonts, preferred);
            fonts.insert(actual.clone(), Object::Ref(*r));
            assigned_fonts.insert(preferred.clone(), actual);
        }
        let mut assigned_gs = BTreeMap::new();
        for (preferred, r) in &gs_refs {
            let actual = unique_resource_name(&gstates, preferred);
            gstates.insert(actual.clone(), Object::Ref(*r));
            assigned_gs.insert(preferred.clone(), actual);
        }

        let overlay = make_stream(idx, node, total, &assigned_fonts, &assigned_gs);
        if overlay.is_empty() {
            continue;
        }
        let overlay_ref = writer.allocate(Object::Stream(Stream::new(Dict::new(), overlay)));

        let save_ref = writer.allocate(Object::Stream(Stream::new(Dict::new(), b"q\n".to_vec())));
        let restore_ref =
            writer.allocate(Object::Stream(Stream::new(Dict::new(), b"\nQ\n".to_vec())));

        let mut parts: Vec<Object> = Vec::new();
        if prepend {
            parts.push(Object::Ref(overlay_ref));
        }
        parts.push(Object::Ref(save_ref));
        push_existing_contents(doc, node, &mut parts);
        parts.push(Object::Ref(restore_ref));
        if !prepend {
            parts.push(Object::Ref(overlay_ref));
        }

        let mut page_dict = node.dict.clone();
        page_dict.insert("Contents".into(), Object::Array(parts));

        if !font_refs.is_empty() || !gs_refs.is_empty() {
            if !font_refs.is_empty() {
                resources.insert("Font".into(), Object::Dict(fonts));
            }
            if !gs_refs.is_empty() {
                resources.insert("ExtGState".into(), Object::Dict(gstates));
            }
            let res_ref = writer.allocate(Object::Dict(resources));
            page_dict.insert("Resources".into(), Object::Ref(res_ref));
        }

        writer.put(page_ref.num, Object::Dict(page_dict));
        touched += 1;
    }

    if touched == 0 {
        return Err(Error::Unsupported("no pages were updated".into()));
    }
    writer.finish()
}

/// Return `node`'s effective `CropBox` clipped strictly inside its `MediaBox` (Tool #4a).
pub fn clip_rect_to_media(node: &PageNode) -> Rect {
    clip_crop_to_media(node.media_box(), Some(node.crop_box()))
}

/// Convert a source PDF page into a lossless, upright, clipped Form XObject.
///
/// The imported page's `CropBox` is clipped strictly to its `MediaBox` in both
/// `/BBox` and an explicit content clip path; `/Matrix` normalises `/Rotate`
/// and `/UserUnit` so the resulting Form XObject occupies `[0, 0, dw, dh]` in
/// canonical upright display points. Returns `(xobject_ref, dw, dh)`.
pub fn build_page_form_xobject(
    b: &mut PdfBuilder,
    src: &Document,
    node: &PageNode,
    map: &mut HashMap<Ref, Ref>,
) -> Result<(Ref, f64, f64)> {
    let crop = clip_rect_to_media(node);
    let [x0, y0, x1, y1] = crop;
    let w = (x1 - x0).abs();
    let h = (y1 - y0).abs();
    if w <= 0.0 || h <= 0.0 || !w.is_finite() || !h.is_finite() {
        return Err(Error::Unsupported(
            "source page has a degenerate or non-finite clipped box".into(),
        ));
    }
    let u = node.user_unit();
    let (dw, dh, matrix) = match node.rotate() {
        90 => (h * u, w * u, [0.0, -u, u, 0.0, -y0 * u, x1 * u]),
        180 => (w * u, h * u, [-u, 0.0, 0.0, -u, x1 * u, y1 * u]),
        270 => (h * u, w * u, [0.0, u, -u, 0.0, y1 * u, -x0 * u]),
        _ => (w * u, h * u, [u, 0.0, 0.0, u, -x0 * u, -y0 * u]),
    };

    let raw_content = page_content_bytes(src, node);
    let clip_prefix = format!("q\n{x0:.4} {y0:.4} {w:.4} {h:.4} re W n\n");
    let mut body = Vec::with_capacity(clip_prefix.len() + raw_content.len() + 3);
    body.extend_from_slice(clip_prefix.as_bytes());
    body.extend_from_slice(&raw_content);
    body.extend_from_slice(b"\nQ\n");

    let resources = match node.effective("Resources") {
        Some(res_obj) => import_object(b, src, res_obj, map)?,
        None => Object::Dict(Dict::new()),
    };

    let mut dict = Dict::new();
    dict.insert("Type".into(), Object::name("XObject"));
    dict.insert("Subtype".into(), Object::name("Form"));
    dict.insert("FormType".into(), Object::Int(1));
    dict.insert(
        "BBox".into(),
        Object::Array(crop.iter().map(|v| Object::Real(*v)).collect()),
    );
    dict.insert(
        "Matrix".into(),
        Object::Array(matrix.iter().map(|v| Object::Real(*v)).collect()),
    );
    dict.insert("Resources".into(), resources);
    let xobj_ref = b.add_stream(dict, body);
    Ok((xobj_ref, dw, dh))
}

/// Stamp a page from `stamp_doc` onto target pages of `doc` as a lossless
/// Form XObject, clipping the stamp page's `CropBox` to its `MediaBox` (Tool #4a)
/// and keeping the stamp upright on rotated target pages.
///
/// An empty `target_pages` slice applies the stamp to every page in `doc`.
pub fn stamp_pdf_page(
    doc: &Document,
    stamp_doc: &Document,
    stamp_page_index: usize,
    target_pages: &[usize],
    opacity: f32,
    behind: bool,
) -> Result<Vec<u8>> {
    let nodes = collect_pages(doc)?;
    let stamp_nodes = collect_pages(stamp_doc)?;
    let Some(stamp_node) = stamp_nodes.get(stamp_page_index) else {
        return Err(Error::Unsupported(format!(
            "stamp page {stamp_page_index} is out of range (stamp document has {} pages)",
            stamp_nodes.len()
        )));
    };
    let targets: Vec<usize> = if target_pages.is_empty() {
        (0..nodes.len()).collect()
    } else {
        target_pages.to_vec()
    };

    let start_num = next_obj_num(doc);
    let mut tmp = PdfBuilder::new();
    if start_num > 1 {
        tmp.insert(Ref::new(start_num - 1, 0), Object::Null);
        tmp.objects.remove(&(start_num - 1));
    }
    let mut stamp_map = HashMap::new();
    let (stamp_ref, sw, sh) =
        build_page_form_xobject(&mut tmp, stamp_doc, stamp_node, &mut stamp_map)?;
    let gs_ref = tmp.add(alpha_gstate(opacity));

    let mut writer = incremental_writer_for(doc);
    for (num, obj) in tmp.objects {
        writer.put(num, obj);
    }

    let mut touched = 0usize;
    for &idx in &targets {
        let Some(node) = nodes.get(idx) else { continue };
        let Some(page_ref) = node.r else { continue };

        let mut resources = node
            .effective("Resources")
            .map(|o| doc.resolve(o))
            .and_then(|o| o.as_dict().cloned())
            .unwrap_or_default();
        let mut xobjects = resources
            .get("XObject")
            .map(|o| doc.resolve(o))
            .and_then(|o| o.as_dict().cloned())
            .unwrap_or_default();
        let mut gstates = resources
            .get("ExtGState")
            .map(|o| doc.resolve(o))
            .and_then(|o| o.as_dict().cloned())
            .unwrap_or_default();

        let xo_name = unique_resource_name(&xobjects, "AFStamp");
        let gs_name = unique_resource_name(&gstates, "AFStampGS");
        xobjects.insert(xo_name.clone(), Object::Ref(stamp_ref));
        gstates.insert(gs_name.clone(), Object::Ref(gs_ref));
        resources.insert("XObject".into(), Object::Dict(xobjects));
        resources.insert("ExtGState".into(), Object::Dict(gstates));
        let res_ref = writer.allocate(Object::Dict(resources));

        let [cx0, cy0, cx1, cy1] = clip_rect_to_media(node);
        let (dw, dh) = node.size();
        let u = node.user_unit();
        let scale_pts = (dw / sw).min(dh / sh);
        let placed_w = sw * scale_pts;
        let placed_h = sh * scale_pts;
        let ox_d = (dw - placed_w) * 0.5;
        let oy_d = (dh - placed_h) * 0.5;
        let (tx, ty) = display_to_user(node, ox_d, dh - oy_d);
        let (ax, ay, bx, by) = display_text_axes(node);
        let s_user = scale_pts / u;
        let overlay = format!(
            "q\n{cx0:.3} {cy0:.3} {:.3} {:.3} re W n\n/{gs_name} gs\n{:.6} {:.6} {:.6} {:.6} {tx:.3} {ty:.3} cm\n/{xo_name} Do\nQ\n",
            cx1 - cx0,
            cy1 - cy0,
            ax * s_user,
            ay * s_user,
            bx * s_user,
            by * s_user,
        )
        .into_bytes();

        let overlay_ref = writer.allocate(Object::Stream(Stream::new(Dict::new(), overlay)));
        let save_ref = writer.allocate(Object::Stream(Stream::new(Dict::new(), b"q\n".to_vec())));
        let restore_ref =
            writer.allocate(Object::Stream(Stream::new(Dict::new(), b"\nQ\n".to_vec())));

        let mut parts = Vec::new();
        if behind {
            parts.push(Object::Ref(overlay_ref));
        }
        parts.push(Object::Ref(save_ref));
        push_existing_contents(doc, node, &mut parts);
        parts.push(Object::Ref(restore_ref));
        if !behind {
            parts.push(Object::Ref(overlay_ref));
        }

        let mut page_dict = node.dict.clone();
        page_dict.insert("Contents".into(), Object::Array(parts));
        page_dict.insert("Resources".into(), Object::Ref(res_ref));
        writer.put(page_ref.num, Object::Dict(page_dict));
        touched += 1;
    }

    if touched == 0 {
        return Err(Error::Unsupported("no pages were stamped".into()));
    }
    writer.finish()
}

pub(crate) fn helvetica_font_dict() -> Object {
    Object::dict([
        ("Type", Object::name("Font")),
        ("Subtype", Object::name("Type1")),
        ("BaseFont", Object::name("Helvetica")),
        ("Encoding", Object::name("WinAnsiEncoding")),
    ])
}

fn helvetica_bold_dict() -> Object {
    Object::dict([
        ("Type", Object::name("Font")),
        ("Subtype", Object::name("Type1")),
        ("BaseFont", Object::name("Helvetica-Bold")),
        ("Encoding", Object::name("WinAnsiEncoding")),
    ])
}

fn alpha_gstate(opacity: f32) -> Object {
    let a = opacity.clamp(0.02, 1.0) as f64;
    Object::dict([
        ("Type", Object::name("ExtGState")),
        ("ca", Object::Real(a)),
        ("CA", Object::Real(a)),
    ])
}

/// Options for applying a diagonal or horizontal text watermark.
#[derive(Clone, Debug)]
pub struct WatermarkOptions {
    pub text: String,
    pub font_size: f64,
    pub color: (f32, f32, f32),
    pub opacity: f32,
    /// Rotation angle in degrees counter-clockwise (e.g. `45.0`).
    pub angle_deg: f64,
    /// If true, draws underneath existing page content.
    pub behind: bool,
    /// Empty means all pages.
    pub pages: Vec<usize>,
}

impl Default for WatermarkOptions {
    fn default() -> Self {
        Self {
            text: "CONFIDENTIAL".to_string(),
            font_size: 48.0,
            color: (0.75, 0.12, 0.15),
            opacity: 0.25,
            angle_deg: 45.0,
            behind: false,
            pages: Vec::new(),
        }
    }
}

/// Stamp a text watermark across selected (or all) pages.
pub fn add_watermark(doc: &Document, opts: &WatermarkOptions) -> Result<Vec<u8>> {
    if opts.text.trim().is_empty() {
        return Err(Error::Unsupported("watermark text cannot be empty".into()));
    }
    let total = collect_pages(doc)?.len();
    let targets: Vec<usize> = if opts.pages.is_empty() {
        (0..total).collect()
    } else {
        opts.pages.clone()
    };

    let mut fonts = BTreeMap::new();
    fonts.insert("AFWm".into(), helvetica_bold_dict());
    let mut gs = BTreeMap::new();
    gs.insert("AFWmGS".into(), alpha_gstate(opts.opacity));

    let fs = opts.font_size.clamp(6.0, 220.0);
    let escaped = pdf_escape_ascii(&opts.text);
    let (r, g, b) = opts.color;

    apply_content_overlay_with_names(
        doc,
        &targets,
        |_idx, node, _tot, font_names, gs_names| {
            let font_name = font_names.get("AFWm").map(String::as_str).unwrap_or("AFWm");
            let gs_name = gs_names.get("AFWmGS").map(String::as_str).unwrap_or("AFWmGS");
            let [x0, y0, x1, y1] = clip_rect_to_media(node);
            let u = node.user_unit();
            let fs_user = fs / u;
            let rad = (opts.angle_deg + node.rotate() as f64).to_radians();
            let cos = rad.cos();
            let sin = rad.sin();
            let approx_w = opts.text.chars().count() as f64 * fs_user * 0.56;
            let cx = (x0 + x1) * 0.5;
            let cy = (y0 + y1) * 0.5;
            // Shift origin back along the rotated text baseline so text centres on (cx, cy).
            let tx = cx - (approx_w * 0.5) * cos + (fs_user * 0.35) * sin;
            let ty = cy - (approx_w * 0.5) * sin - (fs_user * 0.35) * cos;
            format!(
                "q\n{x0:.2} {y0:.2} {:.2} {:.2} re W n\n/{gs_name} gs\n{r:.3} {g:.3} {b:.3} rg\nBT\n/{font_name} {fs_user:.2} Tf\n{cos:.5} {sin:.5} {nsin:.5} {cos:.5} {tx:.2} {ty:.2} Tm\n({escaped}) Tj\nET\nQ\n",
                x1 - x0,
                y1 - y0,
                nsin = -sin,
            )
            .into_bytes()
        },
        opts.behind,
        &fonts,
        &gs,
    )
}

/// Options for page headers and footers.
#[derive(Clone, Debug)]
pub struct HeaderFooterOptions {
    pub header_left: String,
    pub header_center: String,
    pub header_right: String,
    pub footer_left: String,
    pub footer_center: String,
    pub footer_right: String,
    pub font_size: f64,
    pub margin_pts: f64,
    pub color: (f32, f32, f32),
    pub pages: Vec<usize>,
    /// Explicit `{date}` value (e.g. `"2026-04-15"`); `None` uses the current UTC date.
    pub date: Option<String>,
}

impl Default for HeaderFooterOptions {
    fn default() -> Self {
        Self {
            header_left: String::new(),
            header_center: String::new(),
            header_right: String::new(),
            footer_left: String::new(),
            footer_center: "Page {page} of {total}".to_string(),
            footer_right: String::new(),
            font_size: 9.0,
            margin_pts: 24.0,
            color: (0.25, 0.25, 0.30),
            pages: Vec::new(),
            date: None,
        }
    }
}

fn expand_tokens(template: &str, page_1based: usize, total: usize, date: &str) -> String {
    template
        .replace("{page}", &page_1based.to_string())
        .replace("{total}", &total.to_string())
        .replace("{date}", date)
}

/// Add headers and/or footers to pages. Supports `{page}`, `{total}`, `{date}` tokens.
pub fn add_header_footer(doc: &Document, opts: &HeaderFooterOptions) -> Result<Vec<u8>> {
    let total = collect_pages(doc)?.len();
    let targets: Vec<usize> = if opts.pages.is_empty() {
        (0..total).collect()
    } else {
        opts.pages.clone()
    };
    let mut fonts = BTreeMap::new();
    fonts.insert("AFHf".into(), helvetica_font_dict());
    let fs = opts.font_size.clamp(5.0, 48.0);
    let m = opts.margin_pts.max(8.0);
    let (r, g, b) = opts.color;
    let op_date = opts.date.clone().unwrap_or_else(today_iso_date);

    apply_content_overlay_with_names(
        doc,
        &targets,
        |idx, node, tot, font_names, _gs_names| {
            let font_name = font_names.get("AFHf").map(String::as_str).unwrap_or("AFHf");
            let (dw, dh) = node.size();
            let u = node.user_unit();
            let fs_user = fs / u;
            let (a, b_m, c, d_m) = display_text_axes(node);
            let mut s = format!("q\n{r:.3} {g:.3} {b:.3} rg\nBT\n/{font_name} {fs_user:.2} Tf\n");
            let draw = |s: &mut String, text: &str, dy: f64, align: u8| {
                let t = expand_tokens(text, idx + 1, tot, &op_date);
                if t.is_empty() {
                    return;
                }
                let est = t.chars().count() as f64 * fs * 0.50;
                let dx = match align {
                    0 => m,
                    1 => ((dw - est) * 0.5).max(m),
                    _ => (dw - m - est).max(m),
                };
                let (tx, ty) = display_to_user(node, dx, dy);
                s.push_str(&format!(
                    "{a:.0} {b_m:.0} {c:.0} {d_m:.0} {tx:.2} {ty:.2} Tm ({}) Tj\n",
                    pdf_escape_ascii(&t)
                ));
            };
            draw(&mut s, &opts.header_left, m + fs, 0);
            draw(&mut s, &opts.header_center, m + fs, 1);
            draw(&mut s, &opts.header_right, m + fs, 2);
            draw(&mut s, &opts.footer_left, dh - m, 0);
            draw(&mut s, &opts.footer_center, dh - m, 1);
            draw(&mut s, &opts.footer_right, dh - m, 2);
            s.push_str("ET\nQ\n");
            s.into_bytes()
        },
        false,
        &fonts,
        &BTreeMap::new(),
    )
}

/// Options for legal Bates numbering.
#[derive(Clone, Debug)]
pub struct BatesOptions {
    pub prefix: String,
    pub suffix: String,
    pub start_number: u64,
    pub digits: usize,
    pub font_size: f64,
    /// `0` = bottom-right, `1` = bottom-left, `2` = top-right, `3` = top-left.
    pub position: u8,
    pub color: (f32, f32, f32),
}

impl Default for BatesOptions {
    fn default() -> Self {
        Self {
            prefix: "TF-".to_string(),
            suffix: String::new(),
            start_number: 1,
            digits: 6,
            font_size: 9.0,
            position: 0,
            color: (0.12, 0.12, 0.18),
        }
    }
}

/// Apply sequential Bates numbering across the document.
pub fn add_bates_numbering(doc: &Document, opts: &BatesOptions) -> Result<Vec<u8>> {
    let total = collect_pages(doc)?.len();
    if total > 0 && opts.start_number.checked_add((total - 1) as u64).is_none() {
        return Err(Error::Unsupported(format!(
            "Bates sequence overflows u64: start_number={} with {total} pages",
            opts.start_number
        )));
    }
    let targets: Vec<usize> = (0..total).collect();
    let mut fonts = BTreeMap::new();
    fonts.insert("AFBt".into(), helvetica_bold_dict());
    let fs = opts.font_size.clamp(5.0, 36.0);
    let digits = opts.digits.clamp(1, 12);
    let (r, g, b) = opts.color;

    apply_content_overlay_with_names(
        doc,
        &targets,
        |idx, node, _tot, font_names, _gs_names| {
            let font_name = font_names.get("AFBt").map(String::as_str).unwrap_or("AFBt");
            let num = opts
                .start_number
                .checked_add(idx as u64)
                .expect("Bates sequence validated");
            let label = format!("{}{:0width$}{}", opts.prefix, num, opts.suffix, width = digits);
            let (dw, dh) = node.size();
            let u = node.user_unit();
            let fs_user = fs / u;
            let est = label.chars().count() as f64 * fs * 0.56;
            let m = 20.0;
            let (dx, dy) = match opts.position {
                1 => (m, dh - m),
                2 => ((dw - m - est).max(m), m + fs),
                3 => (m, m + fs),
                _ => ((dw - m - est).max(m), dh - m),
            };
            let (tx, ty) = display_to_user(node, dx, dy);
            let (a, b_m, c, d_m) = display_text_axes(node);
            format!(
                "q\n{r:.3} {g:.3} {b:.3} rg\nBT\n/{font_name} {fs_user:.2} Tf\n{a:.0} {b_m:.0} {c:.0} {d_m:.0} {tx:.2} {ty:.2} Tm\n({}) Tj\nET\nQ\n",
                pdf_escape_ascii(&label)
            )
            .into_bytes()
        },
        false,
        &fonts,
        &BTreeMap::new(),
    )
}

/// Options for prepress printer marks.
#[derive(Clone, Debug)]
pub struct PrinterMarksOptions {
    pub crop_marks: bool,
    pub registration_marks: bool,
    pub color_bars: bool,
    pub page_info: bool,
    /// Margin added around the original page box in points (default 36pt = 0.5 in).
    pub margin_pts: f64,
}

impl Default for PrinterMarksOptions {
    fn default() -> Self {
        Self {
            crop_marks: true,
            registration_marks: true,
            color_bars: true,
            page_info: true,
            margin_pts: 36.0,
        }
    }
}

/// Expand MediaBox around the original TrimBox (or CropBox if absent) and draw prepress marks.
pub fn add_printer_marks(doc: &Document, opts: &PrinterMarksOptions) -> Result<Vec<u8>> {
    let nodes = collect_pages(doc)?;
    let total = nodes.len();
    let m = opts.margin_pts.clamp(18.0, 96.0);
    let mut writer = incremental_writer_for(doc);
    let font_ref = writer.allocate(helvetica_font_dict());
    let mut touched = 0usize;

    for (idx, node) in nodes.iter().enumerate() {
        let Some(page_ref) = node.r else { continue };
        let [tx0, ty0, tx1, ty1] = node.trim_box();
        let mx0 = tx0 - m;
        let my0 = ty0 - m;
        let mx1 = tx1 + m;
        let my1 = ty1 + m;
        let bleed = 9.0;

        let mut resources = node
            .effective("Resources")
            .map(|o| doc.resolve(o))
            .and_then(|o| o.as_dict().cloned())
            .unwrap_or_default();
        let mut fonts = resources
            .get("Font")
            .map(|o| doc.resolve(o))
            .and_then(|o| o.as_dict().cloned())
            .unwrap_or_default();
        let pm_font = unique_resource_name(&fonts, "AFPm");
        fonts.insert(pm_font.clone(), Object::Ref(font_ref));
        resources.insert("Font".into(), Object::Dict(fonts));
        let res_ref = writer.allocate(Object::Dict(resources));

        let mut s = String::from("q\n0 0 0 RG\n0.5 w\n");
        let len = (m - 12.0).max(8.0);
        if opts.crop_marks {
            // 4 corners
            for (cx, cy, sx, sy) in [
                (tx0, ty0, -1.0, -1.0),
                (tx1, ty0, 1.0, -1.0),
                (tx0, ty1, -1.0, 1.0),
                (tx1, ty1, 1.0, 1.0),
            ] {
                s.push_str(&format!(
                    "{:.2} {:.2} m {:.2} {:.2} l S\n",
                    cx + sx * 6.0,
                    cy,
                    cx + sx * (6.0 + len),
                    cy
                ));
                s.push_str(&format!(
                    "{:.2} {:.2} m {:.2} {:.2} l S\n",
                    cx,
                    cy + sy * 6.0,
                    cx,
                    cy + sy * (6.0 + len)
                ));
            }
        }
        if opts.registration_marks {
            let centers = [
                ((tx0 + tx1) * 0.5, my0 + m * 0.45),
                ((tx0 + tx1) * 0.5, my1 - m * 0.45),
                (mx0 + m * 0.45, (ty0 + ty1) * 0.5),
                (mx1 - m * 0.45, (ty0 + ty1) * 0.5),
            ];
            for (cx, cy) in centers {
                let r = 5.0;
                // Octagonal crosshair approximation
                s.push_str(&format!(
                    "{:.2} {:.2} m {:.2} {:.2} l {:.2} {:.2} l {:.2} {:.2} l s\n",
                    cx - r, cy, cx, cy + r, cx + r, cy, cx, cy - r
                ));
                s.push_str(&format!(
                    "{:.2} {:.2} m {:.2} {:.2} l S\n{:.2} {:.2} m {:.2} {:.2} l S\n",
                    cx - r * 1.6, cy, cx + r * 1.6, cy,
                    cx, cy - r * 1.6, cx, cy + r * 1.6
                ));
            }
        }
        if opts.color_bars {
            let colors = [
                (0.0, 1.0, 1.0),
                (1.0, 0.0, 1.0),
                (1.0, 1.0, 0.0),
                (0.0, 0.0, 0.0),
                (0.5, 0.5, 0.5),
                (1.0, 0.0, 0.0),
                (0.0, 1.0, 0.0),
                (0.0, 0.0, 1.0),
            ];
            let bw = 14.0;
            let bh = 8.0;
            let bx0 = tx0 + 18.0;
            let by0 = ty1 + m * 0.45 - bh * 0.5;
            for (i, (cr, cg, cb)) in colors.iter().enumerate() {
                s.push_str(&format!(
                    "{cr:.2} {cg:.2} {cb:.2} rg {:.2} {:.2} {bw:.2} {bh:.2} re f\n",
                    bx0 + i as f64 * (bw + 2.0),
                    by0
                ));
            }
        }
        if opts.page_info {
            let label = format!("AcroForge Press Proof  |  Page {} of {}", idx + 1, total);
            s.push_str(&format!(
                "0 0 0 rg BT /{pm_font} 6.5 Tf 1 0 0 1 {:.2} {:.2} Tm ({}) Tj ET\n",
                tx0 + 18.0,
                my0 + 10.0,
                pdf_escape_ascii(&label)
            ));
        }
        s.push_str("Q\n");

        let marks_ref = writer.allocate(Object::Stream(Stream::new(Dict::new(), s.into_bytes())));
        let save_ref = writer.allocate(Object::Stream(Stream::new(Dict::new(), b"q\n".to_vec())));
        let restore_ref =
            writer.allocate(Object::Stream(Stream::new(Dict::new(), b"\nQ\n".to_vec())));

        let mut parts = vec![Object::Ref(save_ref)];
        push_existing_contents(doc, node, &mut parts);
        parts.push(Object::Ref(restore_ref));
        parts.push(Object::Ref(marks_ref));

        let rect_arr = |r: [f64; 4]| Object::Array(r.iter().map(|v| Object::Real(*v)).collect());
        let mut page_dict = node.dict.clone();
        page_dict.insert("MediaBox".into(), rect_arr([mx0, my0, mx1, my1]));
        page_dict.insert("CropBox".into(), rect_arr([mx0, my0, mx1, my1]));
        page_dict.insert("TrimBox".into(), rect_arr([tx0, ty0, tx1, ty1]));
        page_dict.insert(
            "BleedBox".into(),
            rect_arr([tx0 - bleed, ty0 - bleed, tx1 + bleed, ty1 + bleed]),
        );
        page_dict.insert("Contents".into(), Object::Array(parts));
        page_dict.insert("Resources".into(), Object::Ref(res_ref));
        writer.put(page_ref.num, Object::Dict(page_dict));
        touched += 1;
    }

    if touched == 0 {
        return Err(Error::Unsupported("no pages were updated".into()));
    }
    writer.finish()
}

/// Draw a solid translucent background tint behind selected pages.
pub fn add_background(
    doc: &Document,
    rgb: (f32, f32, f32),
    opacity: f32,
    pages: &[usize],
) -> Result<Vec<u8>> {
    let total = collect_pages(doc)?.len();
    let targets: Vec<usize> = if pages.is_empty() {
        (0..total).collect()
    } else {
        pages.to_vec()
    };
    let mut gs = BTreeMap::new();
    gs.insert("AFBgGS".into(), alpha_gstate(opacity));
    let (r, g, b) = rgb;

    apply_content_overlay_with_names(
        doc,
        &targets,
        |_idx, node, _tot, _font_names, gs_names| {
            let gs_name = gs_names.get("AFBgGS").map(String::as_str).unwrap_or("AFBgGS");
            let [x0, y0, x1, y1] = node.media_box();
            format!(
                "q\n/{gs_name} gs\n{r:.3} {g:.3} {b:.3} rg\n{x0:.2} {y0:.2} {:.2} {:.2} re f\nQ\n",
                x1 - x0,
                y1 - y0
            )
            .into_bytes()
        },
        true,
        &BTreeMap::new(),
        &gs,
    )
}

/// Insert permanent text onto a page at display-space `(dx, dy)`.
pub fn overlay_text(
    doc: &Document,
    page: usize,
    dx: f64,
    dy: f64,
    text: &str,
    font_size: f64,
    rgb: (f32, f32, f32),
) -> Result<Vec<u8>> {
    if text.is_empty() {
        return Err(Error::Unsupported("text cannot be empty".into()));
    }
    let mut fonts = BTreeMap::new();
    fonts.insert("AFEdit".into(), helvetica_font_dict());
    let fs = font_size.clamp(4.0, 144.0);
    let (r, g, b) = rgb;
    let lines: Vec<String> = text.lines().map(pdf_escape_ascii).collect();

    apply_content_overlay_with_names(
        doc,
        &[page],
        |_idx, node, _tot, font_names, _gs_names| {
            let font_name = font_names.get("AFEdit").map(String::as_str).unwrap_or("AFEdit");
            let u = node.user_unit();
            let fs_user = fs / u;
            let (ux, uy) = display_to_user(node, dx, dy + fs);
            let (a, b_m, c, d_m) = display_text_axes(node);
            let mut s = format!(
                "q\n{r:.3} {g:.3} {b:.3} rg\nBT\n/{font_name} {fs_user:.2} Tf\n{:.2} TL\n{a:.0} {b_m:.0} {c:.0} {d_m:.0} {ux:.2} {uy:.2} Tm\n",
                fs_user * 1.25
            );
            for (i, line) in lines.iter().enumerate() {
                if i == 0 {
                    s.push_str(&format!("({line}) Tj\n"));
                } else {
                    s.push_str(&format!("({line}) '\n"));
                }
            }
            s.push_str("ET\nQ\n");
            s.into_bytes()
        },
        false,
        &fonts,
        &BTreeMap::new(),
    )
}

/// Update catalog `/Info` entry convenience helper when scrubbing metadata.
pub fn encode_info_value(s: &str) -> Object {
    Object::Str(encode_text_string(s))
}

#[cfg(test)]
mod tests {
    use super::*;
    use acroforge_cos::PdfBuilder;

    fn sample_doc() -> Document {
        let mut b = PdfBuilder::new();
        let pages_ref = b.next_number();
        let mut kids = Vec::new();
        for i in 0..2 {
            let c = b.add_stream(
                Dict::new(),
                format!("BT (Hello {i}) Tj ET").into_bytes(),
            );
            let p = b.add(Object::dict([
                ("Type", Object::name("Page")),
                ("Parent", Object::Ref(Ref::new(pages_ref, 0))),
                (
                    "MediaBox",
                    Object::Array(vec![
                        Object::Int(0),
                        Object::Int(0),
                        Object::Int(595),
                        Object::Int(842),
                    ]),
                ),
                ("Contents", Object::Ref(c)),
            ]));
            kids.push(Object::Ref(p));
        }
        let pages = b.add(Object::dict([
            ("Type", Object::name("Pages")),
            ("Kids", Object::Array(kids)),
            ("Count", Object::Int(2)),
        ]));
        let root = b.add(Object::dict([
            ("Type", Object::name("Catalog")),
            ("Pages", Object::Ref(pages)),
        ]));
        b.root = Some(root);
        Document::from_bytes(b.finish().unwrap()).unwrap()
    }

    #[test]
    fn watermark_header_bates_and_marks_apply_cleanly() {
        let doc = sample_doc();
        let wm = Document::from_bytes(add_watermark(&doc, &WatermarkOptions::default()).unwrap())
            .unwrap();
        let hf = Document::from_bytes(add_header_footer(&wm, &HeaderFooterOptions::default()).unwrap())
            .unwrap();
        let bt = Document::from_bytes(add_bates_numbering(&hf, &BatesOptions::default()).unwrap())
            .unwrap();
        let pm = Document::from_bytes(add_printer_marks(&bt, &PrinterMarksOptions::default()).unwrap())
            .unwrap();
        assert_eq!(collect_pages(&pm).unwrap().len(), 2);
        let p0 = &collect_pages(&pm).unwrap()[0];
        assert!(p0.dict.contains_key("TrimBox"));
        assert!(p0.dict.contains_key("BleedBox"));
    }

    #[test]
    fn duplicate_reverse_and_insert_blank() {
        let doc = sample_doc();
        let dup = Document::from_bytes(duplicate_page(&doc, 0).unwrap()).unwrap();
        assert_eq!(collect_pages(&dup).unwrap().len(), 3);
        let rev = Document::from_bytes(reverse_pages(&dup).unwrap()).unwrap();
        assert_eq!(collect_pages(&rev).unwrap().len(), 3);
        let blanked =
            Document::from_bytes(insert_blank_page(&rev, 1, 612.0, 792.0).unwrap()).unwrap();
        assert_eq!(collect_pages(&blanked).unwrap().len(), 4);
    }

    #[test]
    fn overlay_text_and_background() {
        let doc = sample_doc();
        let bg = Document::from_bytes(add_background(&doc, (0.95, 0.96, 1.0), 0.3, &[]).unwrap())
            .unwrap();
        let txt = Document::from_bytes(
            overlay_text(&bg, 0, 72.0, 72.0, "Added text\nLine 2", 12.0, (0.1, 0.2, 0.8)).unwrap(),
        )
        .unwrap();
        assert_eq!(collect_pages(&txt).unwrap().len(), 2);
        let bytes = page_content_bytes(&txt, &collect_pages(&txt).unwrap()[0]);
        assert!(String::from_utf8_lossy(&bytes).contains("Added text"));
    }

    #[test]
    fn watermarks_allocate_distinct_resource_names() {
        let doc = sample_doc();
        let once = Document::from_bytes(
            add_watermark(
                &doc,
                &WatermarkOptions {
                    opacity: 0.25,
                    ..Default::default()
                },
            )
            .unwrap(),
        )
        .unwrap();
        let twice = Document::from_bytes(
            add_watermark(
                &once,
                &WatermarkOptions {
                    opacity: 0.75,
                    ..Default::default()
                },
            )
            .unwrap(),
        )
        .unwrap();
        let p0 = &collect_pages(&twice).unwrap()[0];
        let res = twice.resolve(p0.effective("Resources").unwrap());
        let gs = twice.resolve(res.get("ExtGState").unwrap());
        let gs_dict = gs.as_dict().unwrap();
        assert!(gs_dict.contains_key("AFWmGS"));
        assert!(gs_dict.contains_key("AFWmGS_1"));
        let ca0 = twice
            .resolve(gs_dict.get("AFWmGS").unwrap())
            .get("ca")
            .and_then(|o| o.as_f64())
            .unwrap();
        let ca1 = twice
            .resolve(gs_dict.get("AFWmGS_1").unwrap())
            .get("ca")
            .and_then(|o| o.as_f64())
            .unwrap();
        assert!((ca0 - 0.25).abs() < 0.01);
        assert!((ca1 - 0.75).abs() < 0.01);
    }

    #[test]
    fn bates_overflow_and_printer_marks_trim_box_and_rotated_text() {
        let doc = sample_doc();
        let overflow = BatesOptions {
            start_number: u64::MAX,
            ..Default::default()
        };
        assert!(add_bates_numbering(&doc, &overflow).is_err());

        let with_trim = Document::from_bytes(
            set_page_box(&doc, &[0], PageBox::TrimBox, [50.0, 60.0, 500.0, 760.0]).unwrap(),
        )
        .unwrap();
        let marked =
            Document::from_bytes(add_printer_marks(&with_trim, &PrinterMarksOptions::default()).unwrap())
                .unwrap();
        let p0 = &collect_pages(&marked).unwrap()[0];
        assert_eq!(p0.trim_box(), [50.0, 60.0, 500.0, 760.0]);

        let rot = Document::from_bytes(crate::rotate_pages(&doc, &[0], 90).unwrap()).unwrap();
        let hf = Document::from_bytes(
            add_header_footer(
                &rot,
                &HeaderFooterOptions {
                    header_center: "H {date}".into(),
                    date: Some("2026-05-01".into()),
                    ..Default::default()
                },
            )
            .unwrap(),
        )
        .unwrap();
        let content = String::from_utf8_lossy(&page_content_bytes(&hf, &collect_pages(&hf).unwrap()[0])).into_owned();
        assert!(content.contains("H 2026-05-01"));
        assert!(content.contains("0 1 -1 0 "));
    }

    #[test]
    fn crop_box_is_clipped_to_media_box_in_watermark_and_pdf_stamp() {
        let mut sb = PdfBuilder::new();
        let spages_ref = Ref::new(sb.next_number(), 0);
        sb.insert(spages_ref, Object::Null);
        let sc = sb.add_stream(Dict::new(), b"BT /F1 12 Tf 10 10 Td (STAMP) Tj ET".to_vec());
        let sf = sb.add(helvetica_font_dict());
        let sp = sb.add(Object::dict([
            ("Type", Object::name("Page")),
            ("Parent", Object::Ref(spages_ref)),
            (
                "MediaBox",
                Object::Array(vec![
                    Object::Int(0),
                    Object::Int(0),
                    Object::Int(200),
                    Object::Int(300),
                ]),
            ),
            // CropBox intentionally overhangs MediaBox on all 4 sides.
            (
                "CropBox",
                Object::Array(vec![
                    Object::Int(-50),
                    Object::Int(-50),
                    Object::Int(350),
                    Object::Int(450),
                ]),
            ),
            ("Resources", Object::dict([("Font", Object::dict([("F1", Object::Ref(sf))]))])),
            ("Contents", Object::Ref(sc)),
        ]));
        sb.set(
            spages_ref,
            Object::dict([
                ("Type", Object::name("Pages")),
                ("Kids", Object::Array(vec![Object::Ref(sp)])),
                ("Count", Object::Int(1)),
            ]),
        );
        let sroot = sb.add(Object::dict([
            ("Type", Object::name("Catalog")),
            ("Pages", Object::Ref(spages_ref)),
        ]));
        sb.root = Some(sroot);
        let stamp_doc = Document::from_bytes(sb.finish().unwrap()).unwrap();
        let stamp_node = &collect_pages(&stamp_doc).unwrap()[0];
        assert_eq!(clip_rect_to_media(stamp_node), [0.0, 0.0, 200.0, 300.0]);
        assert_eq!(
            clip_crop_to_media([0.0, 0.0, 200.0, 300.0], Some([500.0, 500.0, 600.0, 600.0])),
            [0.0, 0.0, 200.0, 300.0]
        );

        let mut dst_b = PdfBuilder::new();
        let mut map = HashMap::new();
        let (xobj, dw, dh) =
            build_page_form_xobject(&mut dst_b, &stamp_doc, stamp_node, &mut map).unwrap();
        assert_eq!((dw, dh), (200.0, 300.0));
        if let Some(Object::Stream(st)) = dst_b.get(xobj) {
            let bbox = st.dict.get("BBox").and_then(|o| o.as_array()).unwrap();
            assert_eq!(bbox[0].as_f64(), Some(0.0));
            assert_eq!(bbox[1].as_f64(), Some(0.0));
            assert_eq!(bbox[2].as_f64(), Some(200.0));
            assert_eq!(bbox[3].as_f64(), Some(300.0));
        } else {
            panic!("expected Form XObject stream");
        }

        // Stamp onto a 90-degree rotated target page and verify upright rotation + clip.
        let target = sample_doc();
        let target_rot =
            Document::from_bytes(crate::rotate_pages(&target, &[0], 90).unwrap()).unwrap();
        let stamped = Document::from_bytes(
            stamp_pdf_page(&target_rot, &stamp_doc, 0, &[0], 0.5, false).unwrap(),
        )
        .unwrap();
        let p0 = &collect_pages(&stamped).unwrap()[0];
        let body = String::from_utf8_lossy(&page_content_bytes(&stamped, p0)).into_owned();
        assert!(
            body.contains("0.00 0.00 595.00 842.00 re W n")
                || body.contains("0.000 0.000 595.000 842.000 re W n")
        );
        assert!(body.contains("/AFStamp Do"));
        assert!(body.contains("/AFStampGS gs"));
    }
}
