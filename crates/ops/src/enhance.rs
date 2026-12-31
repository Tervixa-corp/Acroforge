//! Page enhancement and print-production operations built on `acroforge-cos`.
//!
//! Includes page boxes, reverse/duplicate/insert-blank pages, watermarks,
//! headers & footers, Bates numbering, printer marks, backgrounds, and text
//! overlays. All content edits merge resources cleanly and preserve existing
//! page content inside `q ... Q` graphics-state guards.

use std::collections::BTreeMap;

use acroforge_cos::{
    decode_stream, encode_text_string, Dict, Document, Error, IncrementalWriter, Object, Ref,
    Result, Stream,
};

use crate::assemble::{assemble, Plan, PlacedPage};
use crate::pages::{collect_pages, PageNode, Rect};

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

/// Set any page boundary box (`MediaBox`, `CropBox`, `BleedBox`, `TrimBox`, `ArtBox`).
pub fn set_page_box(
    doc: &Document,
    pages: &[usize],
    box_kind: PageBox,
    rect: Rect,
) -> Result<Vec<u8>> {
    let nodes = collect_pages(doc)?;
    let mut w = IncrementalWriter::new(doc.raw_bytes(), doc.trailer(), next_obj_num(doc));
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
pub fn display_to_user(node: &PageNode, dx: f64, dy: f64) -> (f64, f64) {
    let [x0, y0, x1, y1] = node.crop_box();
    match node.rotate() {
        90 => (x0 + dy, y0 + dx),
        180 => (x1 - dx, y0 + dy),
        270 => (x1 - dy, y1 - dx),
        _ => (x0 + dx, y1 - dy),
    }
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
    let mut writer = IncrementalWriter::new(doc.raw_bytes(), doc.trailer(), next_obj_num(doc));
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
        match node.dict.get("Contents") {
            Some(Object::Array(arr)) => parts.extend(arr.iter().cloned()),
            Some(Object::Ref(r)) => parts.push(Object::Ref(*r)),
            _ => {}
        }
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

fn helvetica_font_dict() -> Object {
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

    let rad = opts.angle_deg.to_radians();
    let cos = rad.cos();
    let sin = rad.sin();
    let fs = opts.font_size.clamp(6.0, 220.0);
    let escaped = pdf_escape_ascii(&opts.text);
    let approx_w = opts.text.chars().count() as f64 * fs * 0.56;
    let (r, g, b) = opts.color;

    apply_content_overlay(
        doc,
        &targets,
        |_idx, node, _tot| {
            let [x0, y0, x1, y1] = node.crop_box();
            let cx = (x0 + x1) * 0.5;
            let cy = (y0 + y1) * 0.5;
            // Shift origin back along the rotated text baseline so text centres on (cx, cy).
            let tx = cx - (approx_w * 0.5) * cos + (fs * 0.35) * sin;
            let ty = cy - (approx_w * 0.5) * sin - (fs * 0.35) * cos;
            format!(
                "q\n/AFWmGS gs\n{r:.3} {g:.3} {b:.3} rg\nBT\n/AFWm {fs:.2} Tf\n{cos:.5} {sin:.5} {nsin:.5} {cos:.5} {tx:.2} {ty:.2} Tm\n({escaped}) Tj\nET\nQ\n",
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
        }
    }
}

fn expand_tokens(template: &str, page_1based: usize, total: usize) -> String {
    template
        .replace("{page}", &page_1based.to_string())
        .replace("{total}", &total.to_string())
        .replace("{date}", "2026-12-30")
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

    apply_content_overlay(
        doc,
        &targets,
        |idx, node, tot| {
            let [x0, y0, x1, y1] = node.crop_box();
            let w = x1 - x0;
            let mut s = format!("q\n{r:.3} {g:.3} {b:.3} rg\nBT\n/AFHf {fs:.2} Tf\n");
            let draw = |s: &mut String, text: &str, y: f64, align: u8| {
                let t = expand_tokens(text, idx + 1, tot);
                if t.is_empty() {
                    return;
                }
                let est = t.chars().count() as f64 * fs * 0.50;
                let x = match align {
                    0 => x0 + m,
                    1 => x0 + (w - est) * 0.5,
                    _ => (x1 - m - est).max(x0 + m),
                };
                s.push_str(&format!(
                    "1 0 0 1 {x:.2} {y:.2} Tm ({}) Tj\n",
                    pdf_escape_ascii(&t)
                ));
            };
            draw(&mut s, &opts.header_left, y1 - m - fs, 0);
            draw(&mut s, &opts.header_center, y1 - m - fs, 1);
            draw(&mut s, &opts.header_right, y1 - m - fs, 2);
            draw(&mut s, &opts.footer_left, y0 + m, 0);
            draw(&mut s, &opts.footer_center, y0 + m, 1);
            draw(&mut s, &opts.footer_right, y0 + m, 2);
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
    let targets: Vec<usize> = (0..total).collect();
    let mut fonts = BTreeMap::new();
    fonts.insert("AFBt".into(), helvetica_bold_dict());
    let fs = opts.font_size.clamp(5.0, 36.0);
    let digits = opts.digits.clamp(1, 12);
    let (r, g, b) = opts.color;

    apply_content_overlay(
        doc,
        &targets,
        |idx, node, _tot| {
            let num = opts.start_number + idx as u64;
            let label = format!("{}{:0width$}{}", opts.prefix, num, opts.suffix, width = digits);
            let [x0, y0, x1, y1] = node.crop_box();
            let est = label.chars().count() as f64 * fs * 0.56;
            let m = 20.0;
            let (x, y) = match opts.position {
                1 => (x0 + m, y0 + m),
                2 => ((x1 - m - est).max(x0 + m), y1 - m - fs),
                3 => (x0 + m, y1 - m - fs),
                _ => ((x1 - m - est).max(x0 + m), y0 + m),
            };
            format!(
                "q\n{r:.3} {g:.3} {b:.3} rg\nBT\n/AFBt {fs:.2} Tf\n1 0 0 1 {x:.2} {y:.2} Tm\n({}) Tj\nET\nQ\n",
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

/// Expand MediaBox around the original TrimBox and draw prepress marks.
pub fn add_printer_marks(doc: &Document, opts: &PrinterMarksOptions) -> Result<Vec<u8>> {
    let nodes = collect_pages(doc)?;
    let total = nodes.len();
    let m = opts.margin_pts.clamp(18.0, 96.0);
    let mut writer = IncrementalWriter::new(doc.raw_bytes(), doc.trailer(), next_obj_num(doc));
    let font_ref = writer.allocate(helvetica_font_dict());

    for (idx, node) in nodes.iter().enumerate() {
        let Some(page_ref) = node.r else { continue };
        let [tx0, ty0, tx1, ty1] = node.crop_box();
        let mx0 = tx0 - m;
        let my0 = ty0 - m;
        let mx1 = tx1 + m;
        let my1 = ty1 + m;
        let bleed = 9.0;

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
                "0 0 0 rg BT /AFPm 6.5 Tf 1 0 0 1 {:.2} {:.2} Tm ({}) Tj ET\n",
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
        match node.dict.get("Contents") {
            Some(Object::Array(arr)) => parts.extend(arr.iter().cloned()),
            Some(Object::Ref(r)) => parts.push(Object::Ref(*r)),
            _ => {}
        }
        parts.push(Object::Ref(restore_ref));
        parts.push(Object::Ref(marks_ref));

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
        fonts.insert("AFPm".into(), Object::Ref(font_ref));
        resources.insert("Font".into(), Object::Dict(fonts));
        let res_ref = writer.allocate(Object::Dict(resources));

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

    apply_content_overlay(
        doc,
        &targets,
        |_idx, node, _tot| {
            let [x0, y0, x1, y1] = node.media_box();
            format!(
                "q\n/AFBgGS gs\n{r:.3} {g:.3} {b:.3} rg\n{x0:.2} {y0:.2} {:.2} {:.2} re f\nQ\n",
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

    apply_content_overlay(
        doc,
        &[page],
        |_idx, node, _tot| {
            let (ux, uy) = display_to_user(node, dx, dy + fs);
            let mut s = format!(
                "q\n{r:.3} {g:.3} {b:.3} rg\nBT\n/AFEdit {fs:.2} Tf\n{:.2} TL\n1 0 0 1 {ux:.2} {uy:.2} Tm\n",
                fs * 1.25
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
}
