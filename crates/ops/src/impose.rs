//! Print imposition suite: N-Up, saddle-stitch booklet, and poster/tile splitting.
//!
//! Every imposition routine imports source pages as lossless PDF Form XObjects
//! (via [`build_page_form_xobject`]), preserving vector paths, fonts, images,
//! transparency, and shared resources without rasterizing. Each imported page's
//! `CropBox` is clipped strictly to its `MediaBox` (Tool #4a), rotated upright
//! according to `/Rotate`, and scaled by `/UserUnit`. Encryption is preserved
//! whenever the source document carries a `SecurityHandler`.

use std::collections::HashMap;

use acroforge_cos::{import_object, Dict, Document, Error, Object, PdfBuilder, Ref, Result};

use crate::enhance::{build_page_form_xobject, helvetica_font_dict, pdf_escape_ascii};
use crate::pages::collect_pages;

/// Output sheet orientation policy for N-Up imposition.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum SheetOrientation {
    /// Use `sheet_width` and `sheet_height` verbatim.
    Fixed,
    /// Automatically choose portrait or landscape to suit the grid/source aspect ratio.
    #[default]
    Auto,
    /// Force portrait (`width <= height`).
    Portrait,
    /// Force landscape (`width >= height`).
    Landscape,
}

/// Options for N-Up imposition (2, 4, 6, 9, 12, 16-up, or custom `cols x rows`).
#[derive(Clone, Debug)]
pub struct NUpOptions {
    /// Number of source pages per output sheet (`2`, `4`, `6`, `9`, `12`, or `16`).
    /// Ignored when both `cols` and `rows` are `Some`.
    pub per_sheet: usize,
    /// Optional explicit column count (`1..=16`, used when paired with `rows`).
    pub cols: Option<usize>,
    /// Optional explicit row count (`1..=16`, used when paired with `cols`).
    pub rows: Option<usize>,
    /// Output sheet width in points (default US Letter `612.0`).
    pub sheet_width: f64,
    /// Output sheet height in points (default US Letter `792.0`).
    pub sheet_height: f64,
    /// Sheet orientation policy (default [`SheetOrientation::Auto`]).
    pub orientation: SheetOrientation,
    /// Outer margin around the grid in points (default `24.0`).
    pub margin_pts: f64,
    /// Gap between adjacent cells in points (default `12.0`).
    pub gutter_pts: f64,
    /// Draw a thin hairline border around each placed cell.
    pub draw_border: bool,
    /// Border stroke width in points (default `0.5`).
    pub border_width: f64,
    /// Border RGB color in `0.0..=1.0`.
    pub border_color: (f32, f32, f32),
    /// Fill cells row-major left-to-right (default `true`); if `false`, column-major.
    pub row_major: bool,
}

impl Default for NUpOptions {
    fn default() -> Self {
        Self {
            per_sheet: 4,
            cols: None,
            rows: None,
            sheet_width: 612.0,
            sheet_height: 792.0,
            orientation: SheetOrientation::Auto,
            margin_pts: 24.0,
            gutter_pts: 12.0,
            draw_border: true,
            border_width: 0.5,
            border_color: (0.45, 0.45, 0.50),
            row_major: true,
        }
    }
}

/// Options for duplex saddle-stitch booklet imposition.
#[derive(Clone, Debug)]
pub struct BookletOptions {
    /// Folded sheet width in points (default US Letter landscape `792.0`).
    pub sheet_width: f64,
    /// Folded sheet height in points (default US Letter landscape `612.0`).
    pub sheet_height: f64,
    /// Outer margin around the sheet in points (default `18.0`).
    pub margin_pts: f64,
    /// Inner gutter around the center fold line in points (default `18.0`).
    pub gutter_pts: f64,
    /// Draw thin hairline borders around each placed page cell.
    pub draw_border: bool,
    /// Draw a subtle vertical dashed fold/crease line down the spine.
    pub draw_fold_line: bool,
    /// Right-to-left binding order (front cover on left). Default `false` (LTR).
    pub right_to_left: bool,
}

impl Default for BookletOptions {
    fn default() -> Self {
        Self {
            sheet_width: 792.0,
            sheet_height: 612.0,
            margin_pts: 18.0,
            gutter_pts: 18.0,
            draw_border: false,
            draw_fold_line: true,
            right_to_left: false,
        }
    }
}

/// Options for poster / tile splitting.
#[derive(Clone, Debug)]
pub struct PosterOptions {
    /// Horizontal tile count (columns, `1..=16`, default `2`).
    pub cols: usize,
    /// Vertical tile count (rows, `1..=16`, default `2`).
    pub rows: usize,
    /// Overlap between adjacent tiles in points (default `18.0` = 0.25 in).
    pub overlap_pts: f64,
    /// Outer margin added around each tile for cut marks/labels in points (default `18.0`).
    pub margin_pts: f64,
    /// Draw corner crop/cut ticks at the tile trim corners.
    pub cut_marks: bool,
    /// Draw small assembly label (`Page N | Tile RrCc`).
    pub tile_labels: bool,
}

impl Default for PosterOptions {
    fn default() -> Self {
        Self {
            cols: 2,
            rows: 2,
            overlap_pts: 18.0,
            margin_pts: 18.0,
            cut_marks: true,
            tile_labels: true,
        }
    }
}

fn resolve_grid(opts: &NUpOptions) -> Result<(usize, usize)> {
    match (opts.cols, opts.rows) {
        (Some(c), Some(r)) => {
            if c == 0 || r == 0 || c > 16 || r > 16 {
                return Err(Error::Unsupported(format!(
                    "invalid N-Up grid {c}x{r} (expected 1..=16 per axis)"
                )));
            }
            Ok((c, r))
        }
        (Some(_), None) | (None, Some(_)) => Err(Error::Unsupported(
            "specify both cols and rows for a custom N-Up grid".into(),
        )),
        (None, None) => match opts.per_sheet {
            2 => Ok((2, 1)),
            4 => Ok((2, 2)),
            6 => Ok((3, 2)),
            9 => Ok((3, 3)),
            12 => Ok((4, 3)),
            16 => Ok((4, 4)),
            other => Err(Error::Unsupported(format!(
                "unsupported N-Up count {other} (expected 2, 4, 6, 9, 12, or 16)"
            ))),
        },
    }
}

fn resolve_sheet_dims(
    width: f64,
    height: f64,
    orientation: SheetOrientation,
    cols: usize,
    rows: usize,
    first_source_size: (f64, f64),
) -> Result<(f64, f64)> {
    if !width.is_finite() || !height.is_finite() || width < 36.0 || height < 36.0 {
        return Err(Error::Unsupported(
            "sheet dimensions must be finite and at least 36 pt".into(),
        ));
    }
    let short = width.min(height);
    let long = width.max(height);
    Ok(match orientation {
        SheetOrientation::Fixed => (width, height),
        SheetOrientation::Portrait => (short, long),
        SheetOrientation::Landscape => (long, short),
        SheetOrientation::Auto => {
            if cols > rows {
                (long, short)
            } else if rows > cols {
                (short, long)
            } else if first_source_size.0 > first_source_size.1 {
                (long, short)
            } else {
                (short, long)
            }
        }
    })
}

fn emit_placed_xobject(
    stream: &mut String,
    xobj_name: &str,
    src_w: f64,
    src_h: f64,
    cx: f64,
    cy: f64,
    cw: f64,
    ch: f64,
) {
    let scale = (cw / src_w).min(ch / src_h);
    let ox = cx + (cw - src_w * scale) * 0.5;
    let oy = cy + (ch - src_h * scale) * 0.5;
    stream.push_str(&format!(
        "q\n{cx:.3} {cy:.3} {cw:.3} {ch:.3} re W n\n{scale:.6} 0 0 {scale:.6} {ox:.3} {oy:.3} cm\n/{xobj_name} Do\nQ\n"
    ));
}

fn emit_border(
    stream: &mut String,
    cx: f64,
    cy: f64,
    cw: f64,
    ch: f64,
    line_width: f64,
    color: (f32, f32, f32),
) {
    let (r, g, b) = color;
    let lw = line_width.clamp(0.1, 12.0);
    stream.push_str(&format!(
        "q\n{r:.3} {g:.3} {b:.3} RG\n{lw:.2} w\n{cx:.3} {cy:.3} {cw:.3} {ch:.3} re S\nQ\n"
    ));
}

fn finish_imposed_doc(
    mut b: PdfBuilder,
    src: &Document,
    pages_root: Ref,
    page_refs: &[Ref],
    src_map: &mut HashMap<Ref, Ref>,
) -> Result<Vec<u8>> {
    b.set(
        pages_root,
        Object::dict([
            ("Type", Object::name("Pages")),
            (
                "Kids",
                Object::Array(page_refs.iter().map(|r| Object::Ref(*r)).collect()),
            ),
            ("Count", Object::Int(page_refs.len() as i64)),
        ]),
    );
    let root = b.add(Object::dict([
        ("Type", Object::name("Catalog")),
        ("Pages", Object::Ref(pages_root)),
    ]));
    b.root = Some(root);

    if let Some(info) = src.trailer().get("Info") {
        let imported = import_object(&mut b, src, info, src_map)?;
        match imported {
            Object::Ref(r) => b.info = Some(r),
            Object::Dict(d) => b.info = Some(b.add(Object::Dict(d))),
            _ => {}
        }
    }

    if let Some(sec) = src.security() {
        let id = if !sec.id0.is_empty() {
            sec.id0.clone()
        } else {
            src.file_id().to_vec()
        };
        if !id.is_empty() {
            b.id0 = id.clone();
            b.id1 = id;
        }
        b.finish_encrypted(sec)
    } else {
        let id = src.file_id().to_vec();
        if !id.is_empty() {
            b.id0 = id.clone();
            b.id1 = id;
        }
        b.finish()
    }
}

/// Impose source pages `N`-up (`2`, `4`, `6`, `9`, `12`, `16`, or custom `cols x rows`)
/// onto output sheets using lossless Form XObjects.
pub fn n_up_pdf(doc: &Document, opts: &NUpOptions) -> Result<Vec<u8>> {
    let nodes = collect_pages(doc)?;
    if nodes.is_empty() {
        return Err(Error::Unsupported("document has no pages to impose".into()));
    }
    let (cols, rows) = resolve_grid(opts)?;
    let (sw, sh) = resolve_sheet_dims(
        opts.sheet_width,
        opts.sheet_height,
        opts.orientation,
        cols,
        rows,
        nodes[0].size(),
    )?;
    if !opts.margin_pts.is_finite() || !opts.gutter_pts.is_finite() {
        return Err(Error::Unsupported("margin and gutter must be finite".into()));
    }
    let margin = opts.margin_pts.max(0.0);
    let gutter = opts.gutter_pts.max(0.0);
    let avail_w = sw - 2.0 * margin - (cols - 1) as f64 * gutter;
    let avail_h = sh - 2.0 * margin - (rows - 1) as f64 * gutter;
    if avail_w < 1.0 || avail_h < 1.0 {
        return Err(Error::Unsupported(
            "margins and gutters exceed sheet dimensions".into(),
        ));
    }
    let cell_w = avail_w / cols as f64;
    let cell_h = avail_h / rows as f64;
    let per_sheet = cols * rows;

    let mut b = PdfBuilder::new();
    let pages_root = b.add(Object::Null);
    let mut src_map: HashMap<Ref, Ref> = HashMap::new();
    let mut xobj_cache: HashMap<usize, (Ref, f64, f64)> = HashMap::new();
    let mut out_pages: Vec<Ref> = Vec::new();

    for chunk in (0..nodes.len()).collect::<Vec<_>>().chunks(per_sheet) {
        let mut xobjects = Dict::new();
        let mut stream = String::new();
        for (slot, &page_idx) in chunk.iter().enumerate() {
            let (row, col) = if opts.row_major {
                (slot / cols, slot % cols)
            } else {
                (slot % rows, slot / rows)
            };
            let cx = margin + col as f64 * (cell_w + gutter);
            let cy = sh - margin - (row + 1) as f64 * cell_h - row as f64 * gutter;

            let (xobj_ref, pw, ph) = if let Some(&cached) = xobj_cache.get(&page_idx) {
                cached
            } else {
                let built = build_page_form_xobject(&mut b, doc, &nodes[page_idx], &mut src_map)?;
                xobj_cache.insert(page_idx, built);
                built
            };
            let name = format!("AFP{slot}");
            xobjects.insert(name.clone(), Object::Ref(xobj_ref));
            emit_placed_xobject(&mut stream, &name, pw, ph, cx, cy, cell_w, cell_h);
            if opts.draw_border {
                emit_border(
                    &mut stream,
                    cx,
                    cy,
                    cell_w,
                    cell_h,
                    opts.border_width,
                    opts.border_color,
                );
            }
        }
        let content_ref = b.add_stream(Dict::new(), stream.into_bytes());
        let resources = Object::dict([("XObject", Object::Dict(xobjects))]);
        let page_ref = b.add(Object::dict([
            ("Type", Object::name("Page")),
            ("Parent", Object::Ref(pages_root)),
            (
                "MediaBox",
                Object::Array(vec![
                    Object::Int(0),
                    Object::Int(0),
                    Object::Real(sw),
                    Object::Real(sh),
                ]),
            ),
            ("Resources", resources),
            ("Contents", Object::Ref(content_ref)),
        ]));
        out_pages.push(page_ref);
    }

    finish_imposed_doc(b, doc, pages_root, &out_pages, &mut src_map)
}

/// Reorder and impose pages into a duplex saddle-stitch booklet.
///
/// Pads the page count up to a multiple of 4 with blank sides and outputs
/// `padded / 2` two-up spread pages: front `[last, first]`, back
/// `[second, second_last]`, and so on (swapped when `right_to_left` is `true`).
pub fn booklet_pdf(doc: &Document, opts: &BookletOptions) -> Result<Vec<u8>> {
    let nodes = collect_pages(doc)?;
    if nodes.is_empty() {
        return Err(Error::Unsupported("document has no pages to impose".into()));
    }
    let sw = opts.sheet_width;
    let sh = opts.sheet_height;
    if !sw.is_finite() || !sh.is_finite() || sw < 72.0 || sh < 36.0 {
        return Err(Error::Unsupported(
            "booklet sheet dimensions must be finite and at least 72x36 pt".into(),
        ));
    }
    if !opts.margin_pts.is_finite() || !opts.gutter_pts.is_finite() {
        return Err(Error::Unsupported("margin and gutter must be finite".into()));
    }
    let margin = opts.margin_pts.max(0.0);
    let gutter = opts.gutter_pts.max(0.0);
    let cell_w = sw * 0.5 - margin - gutter * 0.5;
    let cell_h = sh - 2.0 * margin;
    if cell_w < 1.0 || cell_h < 1.0 {
        return Err(Error::Unsupported(
            "booklet margins and gutter exceed sheet dimensions".into(),
        ));
    }

    let n = nodes.len();
    let padded = n
        .checked_add(3)
        .map(|v| (v / 4) * 4)
        .ok_or_else(|| Error::Unsupported("page count overflows booklet padding".into()))?;
    let sheet_count = padded / 4;

    let mut b = PdfBuilder::new();
    let pages_root = b.add(Object::Null);
    let mut src_map: HashMap<Ref, Ref> = HashMap::new();
    let mut xobj_cache: HashMap<usize, (Ref, f64, f64)> = HashMap::new();
    let mut out_pages: Vec<Ref> = Vec::with_capacity(sheet_count * 2);

    let cells = [
        (margin, margin),
        (sw * 0.5 + gutter * 0.5, margin),
    ];

    for s in 0..sheet_count {
        let mut sides = [
            (padded - 1 - 2 * s, 2 * s),
            (2 * s + 1, padded - 2 - 2 * s),
        ];
        if opts.right_to_left {
            for pair in &mut sides {
                std::mem::swap(&mut pair.0, &mut pair.1);
            }
        }
        for (left_idx, right_idx) in sides {
            let mut xobjects = Dict::new();
            let mut stream = String::new();
            for (slot, page_idx) in [left_idx, right_idx].into_iter().enumerate() {
                let (cx, cy) = cells[slot];
                if page_idx < n {
                    let (xobj_ref, pw, ph) = if let Some(&cached) = xobj_cache.get(&page_idx) {
                        cached
                    } else {
                        let built =
                            build_page_form_xobject(&mut b, doc, &nodes[page_idx], &mut src_map)?;
                        xobj_cache.insert(page_idx, built);
                        built
                    };
                    let name = format!("AFB{slot}");
                    xobjects.insert(name.clone(), Object::Ref(xobj_ref));
                    emit_placed_xobject(&mut stream, &name, pw, ph, cx, cy, cell_w, cell_h);
                }
                if opts.draw_border {
                    emit_border(&mut stream, cx, cy, cell_w, cell_h, 0.5, (0.55, 0.55, 0.60));
                }
            }
            if opts.draw_fold_line {
                let mid_x = sw * 0.5;
                stream.push_str(&format!(
                    "q\n0.65 0.65 0.70 RG\n0.5 w\n[3 3] 0 d\n{mid_x:.3} 0 m {mid_x:.3} {sh:.3} l S\nQ\n"
                ));
            }
            let content_ref = b.add_stream(Dict::new(), stream.into_bytes());
            let mut res_dict = Dict::new();
            if !xobjects.is_empty() {
                res_dict.insert("XObject".into(), Object::Dict(xobjects));
            }
            let page_ref = b.add(Object::dict([
                ("Type", Object::name("Page")),
                ("Parent", Object::Ref(pages_root)),
                (
                    "MediaBox",
                    Object::Array(vec![
                        Object::Int(0),
                        Object::Int(0),
                        Object::Real(sw),
                        Object::Real(sh),
                    ]),
                ),
                ("Resources", Object::Dict(res_dict)),
                ("Contents", Object::Ref(content_ref)),
            ]));
            out_pages.push(page_ref);
        }
    }

    finish_imposed_doc(b, doc, pages_root, &out_pages, &mut src_map)
}

/// Split each source page into a `rows x cols` grid of overlapping tiles using
/// lossless Form XObjects, with optional cut marks and assembly labels.
pub fn poster_split_pdf(doc: &Document, opts: &PosterOptions) -> Result<Vec<u8>> {
    let nodes = collect_pages(doc)?;
    if nodes.is_empty() {
        return Err(Error::Unsupported("document has no pages to split".into()));
    }
    let cols = opts.cols;
    let rows = opts.rows;
    if cols == 0 || rows == 0 || cols > 16 || rows > 16 {
        return Err(Error::Unsupported(format!(
            "invalid poster tile grid {cols}x{rows} (expected 1..=16 per axis)"
        )));
    }
    if !opts.overlap_pts.is_finite() || !opts.margin_pts.is_finite() {
        return Err(Error::Unsupported("overlap and margin must be finite".into()));
    }
    let overlap = opts.overlap_pts.clamp(0.0, 200.0);
    let margin = opts.margin_pts.clamp(0.0, 144.0);

    let mut b = PdfBuilder::new();
    let pages_root = b.add(Object::Null);
    let mut src_map: HashMap<Ref, Ref> = HashMap::new();
    let font_ref = if opts.tile_labels && margin >= 10.0 {
        Some(b.add(helvetica_font_dict()))
    } else {
        None
    };
    let mut out_pages: Vec<Ref> = Vec::with_capacity(nodes.len() * rows * cols);

    for (page_idx, node) in nodes.iter().enumerate() {
        // Build one Form XObject per source page and share it across every tile.
        let (xobj_ref, dw, dh) = build_page_form_xobject(&mut b, doc, node, &mut src_map)?;
        let core_w = dw / cols as f64;
        let core_h = dh / rows as f64;

        for row in 0..rows {
            let ty1 = (dh - row as f64 * core_h + overlap * 0.5).min(dh);
            let ty0 = (dh - (row + 1) as f64 * core_h - overlap * 0.5).max(0.0);
            let th = (ty1 - ty0).max(1.0);

            for col in 0..cols {
                let tx0 = (col as f64 * core_w - overlap * 0.5).max(0.0);
                let tx1 = ((col + 1) as f64 * core_w + overlap * 0.5).min(dw);
                let tw = (tx1 - tx0).max(1.0);

                let out_w = tw + 2.0 * margin;
                let out_h = th + 2.0 * margin;
                let off_x = margin - tx0;
                let off_y = margin - ty0;

                let mut stream = format!(
                    "q\n{margin:.3} {margin:.3} {tw:.3} {th:.3} re W n\n1 0 0 1 {off_x:.3} {off_y:.3} cm\n/AFPg Do\nQ\n"
                );

                if opts.cut_marks && margin >= 6.0 {
                    let tick = (margin - 4.0).clamp(4.0, 14.0);
                    let x_lo = margin;
                    let x_hi = margin + tw;
                    let y_lo = margin;
                    let y_hi = margin + th;
                    stream.push_str("q\n0 0 0 RG\n0.5 w\n");
                    for (cx, cy, sx, sy) in [
                        (x_lo, y_lo, -1.0, -1.0),
                        (x_hi, y_lo, 1.0, -1.0),
                        (x_lo, y_hi, -1.0, 1.0),
                        (x_hi, y_hi, 1.0, 1.0),
                    ] {
                        stream.push_str(&format!(
                            "{:.3} {:.3} m {:.3} {:.3} l S\n",
                            cx + sx * 2.0,
                            cy,
                            cx + sx * (2.0 + tick),
                            cy
                        ));
                        stream.push_str(&format!(
                            "{:.3} {:.3} m {:.3} {:.3} l S\n",
                            cx,
                            cy + sy * 2.0,
                            cx,
                            cy + sy * (2.0 + tick)
                        ));
                    }
                    stream.push_str("Q\n");
                }

                let mut res_dict = Dict::new();
                res_dict.insert(
                    "XObject".into(),
                    Object::dict([("AFPg", Object::Ref(xobj_ref))]),
                );
                if let Some(fr) = font_ref {
                    res_dict.insert("Font".into(), Object::dict([("AFPT", Object::Ref(fr))]));
                    let label = format!(
                        "Page {} | Tile R{}C{} ({cols}x{rows})",
                        page_idx + 1,
                        row + 1,
                        col + 1
                    );
                    stream.push_str(&format!(
                        "q\n0.25 0.25 0.30 rg\nBT\n/AFPT 6.5 Tf\n1 0 0 1 {:.2} 4.00 Tm\n({}) Tj\nET\nQ\n",
                        margin + 2.0,
                        pdf_escape_ascii(&label)
                    ));
                }

                let content_ref = b.add_stream(Dict::new(), stream.into_bytes());
                let page_ref = b.add(Object::dict([
                    ("Type", Object::name("Page")),
                    ("Parent", Object::Ref(pages_root)),
                    (
                        "MediaBox",
                        Object::Array(vec![
                            Object::Int(0),
                            Object::Int(0),
                            Object::Real(out_w),
                            Object::Real(out_h),
                        ]),
                    ),
                    ("Resources", Object::Dict(res_dict)),
                    ("Contents", Object::Ref(content_ref)),
                ]));
                out_pages.push(page_ref);
            }
        }
    }

    finish_imposed_doc(b, doc, pages_root, &out_pages, &mut src_map)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pages::collect_pages;

    fn sample_doc(count: usize, w: i64, h: i64) -> Document {
        let mut b = PdfBuilder::new();
        let pages_ref = Ref::new(b.next_number(), 0);
        b.insert(pages_ref, Object::Null);
        let mut kids = Vec::new();
        for i in 0..count {
            let content = b.add_stream(
                Dict::new(),
                format!("0 0 {w} {h} re S BT /F1 18 Tf 20 20 Td (Page {}) Tj ET", i + 1)
                    .into_bytes(),
            );
            let font = b.add(helvetica_font_dict());
            let p = b.add(Object::dict([
                ("Type", Object::name("Page")),
                ("Parent", Object::Ref(pages_ref)),
                (
                    "MediaBox",
                    Object::Array(vec![
                        Object::Int(0),
                        Object::Int(0),
                        Object::Int(w),
                        Object::Int(h),
                    ]),
                ),
                ("Resources", Object::dict([("Font", Object::dict([("F1", Object::Ref(font))]))])),
                ("Contents", Object::Ref(content)),
            ]));
            kids.push(Object::Ref(p));
        }
        b.set(
            pages_ref,
            Object::dict([
                ("Type", Object::name("Pages")),
                ("Kids", Object::Array(kids)),
                ("Count", Object::Int(count as i64)),
            ]),
        );
        let root = b.add(Object::dict([
            ("Type", Object::name("Catalog")),
            ("Pages", Object::Ref(pages_ref)),
        ]));
        b.root = Some(root);
        Document::from_bytes(b.finish().unwrap()).unwrap()
    }

    #[test]
    fn n_up_imposes_2_4_9_16_and_rejects_invalid() {
        let doc = sample_doc(10, 612, 792);
        for (per, expected) in [(2, 5), (4, 3), (9, 2), (16, 1)] {
            let out = n_up_pdf(
                &doc,
                &NUpOptions {
                    per_sheet: per,
                    ..Default::default()
                },
            )
            .unwrap();
            let parsed = Document::from_bytes(out).unwrap();
            let pages = collect_pages(&parsed).unwrap();
            assert_eq!(pages.len(), expected, "failed for {per}-up");
            assert!(pages[0].dict.get("Parent").is_some());
        }
        assert!(n_up_pdf(
            &doc,
            &NUpOptions {
                per_sheet: 3,
                ..Default::default()
            }
        )
        .is_err());
        assert!(n_up_pdf(
            &doc,
            &NUpOptions {
                cols: Some(0),
                rows: Some(2),
                ..Default::default()
            }
        )
        .is_err());
    }

    #[test]
    fn n_up_landscape_auto_and_column_major_and_encryption() {
        let plain = sample_doc(4, 612, 792);
        let sec = acroforge_cos::SecurityHandler::new_aes128(
            "pw",
            "ow",
            0xFFFF_FFFC,
            b"0123456789abcdef",
        );
        let enc_bytes =
            crate::assemble::assemble_encrypted(&[&plain], &crate::Plan::all(&[&plain]).unwrap(), &sec)
                .unwrap();
        let enc = Document::from_bytes_with_password(enc_bytes, b"pw").unwrap();

        let out = n_up_pdf(
            &enc,
            &NUpOptions {
                per_sheet: 2,
                row_major: false,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(Document::from_bytes(out.clone()).is_err());
        let reopened = Document::from_bytes_with_password(out, b"pw").unwrap();
        assert!(reopened.security().is_some());
        let pages = collect_pages(&reopened).unwrap();
        assert_eq!(pages.len(), 2);
        // 2-up (2x1) auto-selects landscape.
        let (w, h) = pages[0].size();
        assert!(w > h);
    }

    #[test]
    fn booklet_pads_and_orders_saddle_stitch_spreads() {
        for (input, expected_sides) in [(1, 2), (3, 2), (4, 2), (5, 4), (8, 4)] {
            let doc = sample_doc(input, 400, 600);
            let out = booklet_pdf(&doc, &BookletOptions::default()).unwrap();
            let parsed = Document::from_bytes(out).unwrap();
            assert_eq!(collect_pages(&parsed).unwrap().len(), expected_sides);
        }

        // Verify 4-page spread contents: Front = [Page 4, Page 1], Back = [Page 2, Page 3].
        let doc = sample_doc(4, 400, 600);
        let out = Document::from_bytes(booklet_pdf(&doc, &BookletOptions::default()).unwrap()).unwrap();
        let pages = collect_pages(&out).unwrap();
        let front_res = out.resolve(pages[0].effective("Resources").unwrap());
        let front_xo = out.resolve(front_res.get("XObject").unwrap());
        let s0 = match out.resolve(front_xo.get("AFB0").unwrap()) {
            Object::Stream(s) => s,
            _ => panic!("expected Form XObject"),
        };
        let b0 = acroforge_cos::decode_stream(&s0).unwrap();
        let s1 = match out.resolve(front_xo.get("AFB1").unwrap()) {
            Object::Stream(s) => s,
            _ => panic!("expected Form XObject"),
        };
        let b1 = acroforge_cos::decode_stream(&s1).unwrap();
        assert!(String::from_utf8_lossy(&b0).contains("Page 4"));
        assert!(String::from_utf8_lossy(&b1).contains("Page 1"));

        // RTL swaps front cover onto left half.
        let rtl = Document::from_bytes(
            booklet_pdf(
                &doc,
                &BookletOptions {
                    right_to_left: true,
                    ..Default::default()
                },
            )
            .unwrap(),
        )
        .unwrap();
        let rpage = &collect_pages(&rtl).unwrap()[0];
        let rres = rtl.resolve(rpage.effective("Resources").unwrap());
        let rxo = rtl.resolve(rres.get("XObject").unwrap());
        let rs0 = match rtl.resolve(rxo.get("AFB0").unwrap()) {
            Object::Stream(s) => s,
            _ => panic!("expected Form XObject"),
        };
        let rb0 = acroforge_cos::decode_stream(&rs0).unwrap();
        assert!(String::from_utf8_lossy(&rb0).contains("Page 1"));
    }

    #[test]
    fn poster_split_tiles_with_overlap_marks_and_labels() {
        let doc = sample_doc(2, 400, 600);
        let out = poster_split_pdf(
            &doc,
            &PosterOptions {
                cols: 2,
                rows: 3,
                overlap_pts: 20.0,
                margin_pts: 18.0,
                cut_marks: true,
                tile_labels: true,
            },
        )
        .unwrap();
        let parsed = Document::from_bytes(out).unwrap();
        let pages = collect_pages(&parsed).unwrap();
        assert_eq!(pages.len(), 12);
        let first_content = String::from_utf8_lossy(&crate::page_content_bytes(&parsed, &pages[0])).into_owned();
        assert!(first_content.contains("Tile R1C1 \\(2x3\\)"));
        assert!(first_content.contains("/AFPg Do"));
        // First tile width = core_w (200) + half overlap (10) + 2 * margin (36) = 246.
        let (tw, th) = pages[0].size();
        assert!((tw - 246.0).abs() < 0.1);
        assert!((th - 246.0).abs() < 0.1);
    }
}
